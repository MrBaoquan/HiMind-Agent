import { createContext } from 'react';
import type { PluginApplication } from '../data/quickAccess';

export const PluginApplicationContext = createContext<{
  applications: PluginApplication[];
  open: (id: string) => void;
} | null>(null);
