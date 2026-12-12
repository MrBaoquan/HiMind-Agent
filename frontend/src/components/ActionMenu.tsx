import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { ChevronDown } from 'lucide-react';

// 全应用唯一的聚合入口。设计规则：
//   · 一屏只出现一个（页面级、详情级、卡片级）→ 带文字 + 下拉箭头，让人看得见里面装了什么；
//   · 一屏可能出现多个（列表行）→ 只留图标，避免重复标签把列表压花。
// 行为上补齐原生 <details> 缺的三件事：点外部关闭、Esc 关闭（焦点回到触发器）、选中后关闭；
// 并保证同一时刻只开一个。面板用 fixed 定位，按触发器位置计算，放不下自动翻到上方。
const PANEL_GAP = 6;
const PANEL_MARGIN = 8;

let activeMenuCloser: (() => void) | null = null;
const MENU_ITEMS = '[role="menuitem"], [role="menuitemcheckbox"], [role="menuitemradio"]';

export function ActionMenu({ label, icon, title, variant = 'default', disabled = false, className, panelClassName = 'app-menu-dropdown', panelWidth, topBoundary, align = 'end', onOpen, restoreFocusOnSelect = false, children }: {
  /** 可见文字。给了就是"页面级/详情级"入口；不给则渲染成纯图标按钮 */
  label?: string;
  icon: ReactNode;
  title?: string;
  variant?: 'default' | 'primary' | 'icon';
  disabled?: boolean;
  className?: string;
  panelClassName?: string;
  /** 用于定位估算的面板宽度；缺省按菜单皮肤 208px */
  panelWidth?: number;
  topBoundary?: string;
  align?: 'start' | 'end';
  onOpen?: () => void;
  restoreFocusOnSelect?: boolean;
  children: (close: () => void) => ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const menuId = useId();
  const entryFocus = useRef<'first' | 'last' | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const panelRef = useRef<HTMLDivElement | null>(null);
  const menuItems = () => Array.from(panelRef.current?.querySelectorAll<HTMLElement>(MENU_ITEMS) ?? [])
    .filter(item => item.getClientRects().length && !item.matches(':disabled, [aria-disabled="true"]'));

  const close = useCallback(() => {
    setOpen(false);
    entryFocus.current = null;
    if (activeMenuCloser === close) activeMenuCloser = null;
  }, []);

  const place = useCallback(() => {
    const rect = triggerRef.current?.getBoundingClientRect();
    const panel = panelRef.current;
    if (!rect || !panel) return;
    const width = panel.offsetWidth || panelWidth || 208;
    const height = panel.scrollHeight + panel.offsetHeight - panel.clientHeight;
    const preferred = align === 'end' ? rect.right - width : rect.left;
    const left = Math.max(PANEL_MARGIN, Math.min(preferred, window.innerWidth - width - PANEL_MARGIN));
    const below = rect.bottom + PANEL_GAP;
    const floor = topBoundary ? document.querySelector(topBoundary)?.getBoundingClientRect().bottom ?? PANEL_MARGIN : PANEL_MARGIN;
    const bottom = window.innerHeight - PANEL_MARGIN;
    const top = Math.max(floor, below + height > bottom ? Math.min(rect.top - PANEL_GAP, bottom) - height : below);
    panel.style.top = `${top}px`;
    panel.style.left = `${left}px`;
    panel.style.maxHeight = `${Math.max(0, bottom - top)}px`;
    panel.style.visibility = 'visible';
  }, [align, panelWidth, topBoundary]);

  // 先渲染再测量，测量发生在绘制前，所以不会闪一下错位。
  useLayoutEffect(() => {
    if (!open) return;
    place();
    if (!entryFocus.current) return;
    const items = menuItems();
    const target = entryFocus.current === 'last' ? items[items.length - 1] : items[0];
    entryFocus.current = null;
    (target ?? panelRef.current)?.focus();
  }, [open, place]);

  useEffect(() => {
    if (!open) return;
    const handlePointerDown = (event: PointerEvent) => {
      if (!triggerRef.current?.contains(event.target as Node) && !panelRef.current?.contains(event.target as Node)) close();
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      close();
      triggerRef.current?.focus();
    };
    const handleLayoutChange = () => place();
    document.addEventListener('pointerdown', handlePointerDown, true);
    document.addEventListener('keydown', handleKeyDown, true);
    window.addEventListener('resize', handleLayoutChange);
    window.addEventListener('scroll', handleLayoutChange, true);
    return () => {
      document.removeEventListener('pointerdown', handlePointerDown, true);
      document.removeEventListener('keydown', handleKeyDown, true);
      window.removeEventListener('resize', handleLayoutChange);
      window.removeEventListener('scroll', handleLayoutChange, true);
    };
  }, [open, close, place]);

  useEffect(() => () => {
    if (activeMenuCloser === close) activeMenuCloser = null;
  }, [close]);

  const toggle = (focus?: 'first' | 'last') => {
    if (disabled) return;
    if (open) {
      close();
      return;
    }
    if (activeMenuCloser && activeMenuCloser !== close) activeMenuCloser();
    activeMenuCloser = close;
    entryFocus.current = focus ?? null;
    onOpen?.();
    setOpen(true);
  };

  const triggerClass = variant === 'primary'
    ? 'btn btn-primary'
    : variant === 'icon' || !label
      ? `btn btn-icon${open ? ' is-open' : ''}`
      : 'btn';

  return (
    <div className={['action-menu', className].filter(Boolean).join(' ')}>
      <button
        type="button"
        ref={triggerRef}
        className={triggerClass}
        title={title || label}
        aria-label={title || label}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        disabled={disabled}
        onClick={event => toggle(event.detail === 0 ? 'first' : undefined)}
        onKeyDown={event => {
          if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
          event.preventDefault();
          const last = event.key === 'ArrowUp';
          if (open) {
            const items = menuItems();
            (last ? items[items.length - 1] : items[0])?.focus();
          } else toggle(last ? 'last' : 'first');
        }}
      >
        {icon}
        {label ? <span>{label}</span> : null}
        {label ? <ChevronDown size={13} aria-hidden="true" /> : null}
      </button>
      {open ? (
        <div
          ref={panelRef}
          id={menuId}
          className={['action-menu-panel', panelClassName].filter(Boolean).join(' ')}
          role="menu"
          aria-label={title || label}
          tabIndex={-1}
          onKeyDown={event => {
            if (event.key === 'Tab') {
              close();
              triggerRef.current?.focus({ preventScroll: true });
              return;
            }
            if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
            const items = menuItems();
            if (!items.length) return;
            event.preventDefault();
            const index = items.indexOf(document.activeElement as HTMLElement);
            const next = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
              : event.key === 'ArrowDown' ? (index + 1) % items.length : (Math.max(0, index) + items.length - 1) % items.length;
            items[next].focus();
          }}
        >
          {children(restoreFocusOnSelect ? () => {
            close();
            triggerRef.current?.focus({ preventScroll: true });
          } : close)}
        </div>
      ) : null}
    </div>
  );
}

/** 与标题栏菜单一致的菜单行：图标 + 文字（+ 右侧状态/徽标）。 */
export function ActionMenuItem({ icon, label, title, ariaLabel, state, badge, danger = false, disabled = false, onClick }: {
  icon: ReactNode;
  label: string;
  title?: string;
  /** 可见文字只是短名时（例如分组菜单里只剩模型名），用它补全读屏听到的完整含义。 */
  ariaLabel?: string;
  state?: string;
  badge?: ReactNode;
  danger?: boolean;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <button type="button" role="menuitem" className={danger ? 'danger' : undefined} title={title} aria-label={ariaLabel} disabled={disabled} onClick={onClick}>
      {icon}
      <span>{label}</span>
      {state ? <small className="extension-source-menu-state">{state}</small> : null}
      {badge}
    </button>
  );
}
