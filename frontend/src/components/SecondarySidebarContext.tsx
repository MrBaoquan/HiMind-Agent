import { createContext, useContext, useLayoutEffect, useRef, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

export type SidebarRegion = 'workflows' | 'schedules' | 'plugin-apps' | 'personal-chat' | 'tasks';
export const SecondarySidebarContext = createContext<{
  host: HTMLElement | null;
  region: SidebarRegion | null;
  visible: boolean;
  open: () => void;
  close: () => void;
} | null>(null);
export const useSecondarySidebar = () => useContext(SecondarySidebarContext);

/** Page state stays in its owner; the shell provides the shared navigation slot. */
export function SecondarySidebarPortal({ region, children }: { region: SidebarRegion; children: ReactNode }) {
  const sidebar = useSecondarySidebar();
  const body = useRef<HTMLDivElement>(null);
  const scroll = useRef<number[]>([]);
  const attached = Boolean(sidebar?.host && sidebar.region === region);
  useLayoutEffect(() => {
    if (!attached || !body.current) return;
    const nodes = [...body.current.querySelectorAll<HTMLElement>('[data-sidebar-scroll],.workflow-list,.workflow-run-list')];
    nodes.forEach((node,index) => { node.scrollTop = scroll.current[index] || 0; });
    return () => { scroll.current = nodes.map(node => node.scrollTop); };
  }, [attached]);
  return attached ? createPortal(<div className="secondary-sidebar-content" ref={body}>{children}</div>, sidebar!.host!) : null;
}
