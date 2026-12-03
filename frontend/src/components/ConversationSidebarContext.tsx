import { createContext, useContext } from 'react';

/** Conversation content stays mounted while its navigation sidebar is visible only in the chat region. */
export const ConversationSidebarContext = createContext<{
  host: HTMLElement | null;
  visible: boolean;
  onToolsOpen?: (open: boolean) => void;
  activate: (keepSidebar?: boolean) => void;
} | null>(null);

export const useConversationSidebar = () => useContext(ConversationSidebarContext);
