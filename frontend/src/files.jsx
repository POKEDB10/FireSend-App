// The page of the windows files open in (files.html). The main window's page is main.jsx.
import { createRoot } from 'react-dom/client';
import './styles/tokens.css';
import './index.css';
import './ui-animations.css';
import AppRecoveryBoundary from './components/AppRecoveryBoundary.jsx';
import FilesWindow from './components/FilesWindow.jsx';
import { DialogProvider } from './dialogs/DialogProvider.jsx';
import { applyPerformancePrefs, readPerformancePrefs } from './services/performancePrefs.js';
import { refuseStrayFileDrops } from './services/droppedFiles.js';
import { applyThemeTokens, getStoredActiveThemeId, getStoredDensity } from './theme/themeEngine.js';

applyThemeTokens(getStoredActiveThemeId(), getStoredDensity());
applyPerformancePrefs(readPerformancePrefs());
refuseStrayFileDrops();

createRoot(document.getElementById('root')).render(
  <AppRecoveryBoundary>
    <DialogProvider>
      <FilesWindow />
    </DialogProvider>
  </AppRecoveryBoundary>,
);
