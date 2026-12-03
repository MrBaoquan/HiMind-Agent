import { useAppearance } from '../appearance/store';
import '../appearance/bootstrap';

export type AppTheme = 'system' | 'light' | 'dark';

export function useAppTheme() {
  const { preferences, updateAppearance } = useAppearance();
  function updateTheme(next: AppTheme) {
    updateAppearance({ colorMode: next });
  }
  return { theme: preferences.colorMode, updateTheme };
}
