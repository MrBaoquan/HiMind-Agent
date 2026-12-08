import { ArrowLeft } from 'lucide-react';
import { useId, useLayoutEffect, useRef, type CSSProperties, type ReactNode } from 'react';
import { PanelSplitter } from './PanelSplitter';
import { usePanelWidth } from './usePanelWidth';
import { SecondarySidebarPortal, useSecondarySidebar, type SidebarRegion } from './SecondarySidebarContext';

export function WorkflowSplitView({ children, detailRequested, onReturnToList, sidebarRegion, navigationHeader }: {
  children: [ReactNode, ReactNode];
  detailRequested: boolean;
  onReturnToList: () => void;
  sidebarRegion?: SidebarRegion;
  navigationHeader?: ReactNode;
}) {
  const sidebar = useSecondarySidebar();
  const shellLayout = Boolean(sidebar && sidebarRegion);
  const listId = useId();
  const pane = usePanelWidth('himind.automation-list.width', { initial: 300, min: 220, max: 440, contentMin: 500 });
  const compact = pane.available > 0 && pane.available < 740;
  const showingDetail = compact && detailRequested;
  const listTrigger = useRef<HTMLElement | null>(null);
  const back = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (showingDetail && listTrigger.current) back.current?.focus({ preventScroll: true });
  }, [showingDetail]);
  const returnToList = () => {
    onReturnToList();
    requestAnimationFrame(() => listTrigger.current?.focus({ preventScroll: true }));
  };
  if (shellLayout) return <>
    <SecondarySidebarPortal region={sidebarRegion!}>
      {navigationHeader}
      <div className="region-object-list" onClickCapture={event => {
        if (event.target instanceof Element && event.target.closest('.workflow-list-item > button:first-child,.workflow-list-issue,.schedule-list-item > button:first-child,.workflow-run-list > button,.card-header button')) sidebar?.close();
      }}>{children[0]}</div>
    </SecondarySidebarPortal>
    <div className="region-object-content">{children[1]}</div>
  </>;
  return <div ref={pane.host} className={`workflow-layout automation-split-view${compact ? ' is-compact' : ''}`}
    style={{ '--automation-list-width': `${pane.width}px` } as CSSProperties}>
    <div id={listId} hidden={showingDetail} className="automation-list-column" onFocusCapture={event => {
      if (event.target instanceof HTMLElement) listTrigger.current = event.target;
    }}>{children[0]}</div>
    {!compact ? <PanelSplitter label="调整自动化列表宽度" controls={listId} width={pane.width} min={220} max={pane.max} defaultWidth={300}
      side="left" onResize={pane.resize} onSave={pane.save} /> : null}
    <div className="automation-detail-column" hidden={compact && !showingDetail} onKeyDown={event => {
      if (showingDetail && event.target === back.current && event.key === 'Escape') returnToList();
    }}>
      {showingDetail ? <button type="button" ref={back} className="btn automation-list-return" onClick={returnToList}>
        <ArrowLeft size={15} aria-hidden="true" />返回列表
      </button> : null}
      {children[1]}
    </div>
  </div>;
}
