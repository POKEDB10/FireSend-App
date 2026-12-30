import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (p) => readFileSync(join(SRC, p), 'utf8');

it('the unreachable utility drawer and the components only it rendered are gone', () => {
  for (const f of [
    'components/shell/UtilityDrawer.jsx',
    'components/shell/ToolsTab.jsx',
    'components/WizardModal.jsx',
    'components/SetupPanel.jsx',
    'components/GlobalStats.jsx',
  ]) {
    expect(existsSync(join(SRC, f)), f).toBe(false);
  }
  expect(read('components/shell/WorkbenchShell.jsx')).not.toMatch(/UtilityDrawer|activeUtilityTab|onSetActiveUtilityTab|handleDrawer|utilityDrawer/);
  expect(read('App.jsx')).not.toMatch(/activeUtilityTab|setActiveUtilityTab|onOpenUtilityDrawer/);
  expect(read('index.css')).not.toMatch(/fs-utility-drawer|fs-drawer-tab|fs-tools-(tab|card|script)|@keyframes\s+fs-surface-enter\b/);
});

it('the MCP settings panel and the dock Sync tab stay', () => {
  expect(existsSync(join(SRC, 'pages/settings/McpAccessSection.jsx'))).toBe(true);
  expect(existsSync(join(SRC, 'components/shell/SyncingTab.jsx'))).toBe(true);
});
