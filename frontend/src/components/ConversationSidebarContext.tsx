import { createContext, useContext } from 'react';

/** The existing conversation history renders into the persistent application sidebar. */
export const ConversationSidebarContext = createContext<{
  host: HTMLElement | null;
  visible: boolean;
  activate: (keepSidebar?: boolean) => void;
} | null>(null);

export const useConversationSidebar = () => useContext(ConversationSidebarContext);
