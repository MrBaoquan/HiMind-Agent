import { installDesktopInteraction } from './desktopInteraction';
const dispose = installDesktopInteraction(document);
if (import.meta.hot) import.meta.hot.dispose(dispose);
