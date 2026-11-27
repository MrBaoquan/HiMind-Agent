import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { BusyIndicator } from '../../src/components/BusyIndicator';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <main>
      <div className="development-build-progress" role="status" aria-live="polite">
        <BusyIndicator size={16} />
        <span>正在检查项目并生成版本</span>
      </div>
    </main>
  </StrictMode>,
);
