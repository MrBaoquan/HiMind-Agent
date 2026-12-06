import { useEffect, useRef, type KeyboardEvent, type ReactNode } from 'react';
import { ChevronDown, Terminal } from 'lucide-react';
import type { ManagedProvider } from '../services/managedSessions';

const executorLogos: Partial<Record<ManagedProvider, string>> = {
  'personal.codex': 'codex',
  'personal.claude': 'claude',
  'acp.deepseek-harness': 'deepseek',
  'acp.opencode': 'opencode',
  'acp.workbuddy': 'workbuddy',
};

export function ExecutorLogo({ provider }: { provider: ManagedProvider }) {
  const logo = executorLogos[provider];
  return logo ? <img className="conversation-executor-logo" src={`/brand/executors/${logo}.svg`}
    width={16} height={16} alt="" />
    : <Terminal size={16} aria-hidden="true" />;
}

export function navigateMenu(event: KeyboardEvent<HTMLElement>) {
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
  const items = [...event.currentTarget.querySelectorAll<HTMLElement>('button:not(:disabled)')];
  if (!items.length) return;
  const current = items.findIndex(item => item === document.activeElement);
  const index = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
    : current < 0 ? Number(event.key === 'ArrowUp') * (items.length - 1)
    : (current + (event.key === 'ArrowUp' ? -1 : 1) + items.length) % items.length;
  event.preventDefault();
  items[index]?.focus();
}

export function ConversationToolbarMenu({ label, value, icon, kind, executor, disabled, onOpen, onClose, children }: {
  label: string;
  value: string;
  icon: ReactNode;
  kind: 'executor' | 'permission' | 'context';
  executor?: ManagedProvider;
  disabled?: boolean;
  onOpen?: () => void;
  onClose?: () => void;
  children: (close: () => void) => ReactNode;
}) {
  const details = useRef<HTMLDetailsElement>(null);
  const summary = useRef<HTMLElement>(null);
  function close(focus = true) {
    if (details.current) details.current.open = false;
    if (focus) summary.current?.focus({ preventScroll: true });
  }
  useEffect(() => {
    function dismiss(event: PointerEvent) {
      if (event.target instanceof Node && details.current?.open && !details.current.contains(event.target)) close(false);
    }
    document.addEventListener('pointerdown', dismiss, true);
    return () => document.removeEventListener('pointerdown', dismiss, true);
  }, []);
  useEffect(() => { if (disabled && details.current?.open) close(false); }, [disabled]);

  return <details ref={details} className={`conversation-toolbar-menu is-${kind}`}
    onToggle={event => {
      if (!event.currentTarget.open) { onClose?.(); return; }
      document.querySelectorAll<HTMLDetailsElement>('.conversation-toolbar-menu[open]').forEach(menu => {
        if (menu !== event.currentTarget) menu.open = false;
      });
      onOpen?.();
    }}
    onBlur={event => {
      if (event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget)) close(false);
    }}
    onKeyDown={event => {
      if (event.nativeEvent.isComposing || !event.currentTarget.open) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        close();
      } else if (event.target === summary.current || (event.target instanceof HTMLElement && event.target.tagName === 'BUTTON')) {
        navigateMenu(event);
      }
    }}>
    <summary ref={summary} className="conversation-composer-model-trigger" data-executor={executor} aria-label={label} aria-disabled={disabled}
      aria-description={value || undefined} title={value ? `${label} · ${value}` : label} onClick={event => { if (disabled) event.preventDefault(); }}>
      {icon}{kind === 'permission' ? <><span>{value}</span><ChevronDown size={12} aria-hidden="true" /></> : null}
    </summary>
    <div className="conversation-toolbar-options" role="group" aria-label={label}>{children(close)}</div>
  </details>;
}
