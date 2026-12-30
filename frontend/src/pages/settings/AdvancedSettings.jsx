import { memo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ADVANCED_CATEGORIES } from './settingsSchema.js';
import { fieldMatches, SettingField, SettingsGroup, SettingsRow, visibleFields } from './SettingField.jsx';
import ThemeStudioPanel from '../../components/settings/ThemeStudioPanel.jsx';
import McpAccessSection from './McpAccessSection.jsx';
import KnownHostsSection from './KnownHostsSection.jsx';
import { useSettingsActions } from './settingsActions.jsx';
import { Button } from '../../components/ui/Button.jsx';
import { Input } from '../../components/ui/Input.jsx';
import { Tab } from '../../components/ui/Tabs.jsx';
import { ModalOverlay, ModalPanel } from '../../components/ui/Modal.jsx';
import { useModalFocus } from '../../hooks/useModalFocus.js';
import { usePlatform } from '../../hooks/usePlatform.js';

const RESET_HELP = 'The theme and all settings go back to their defaults. Connections are kept.';

// The theme panel has no rows in SETTINGS_FIELDS.
const APPEARANCE_WORDS = 'theme colours row spacing size of everything zoom text size corners';

export function AdvancedSettings({
  client,
  settings,
  transferSettings,
  themeMode,
  onThemeModeChange,
  onUpdateSetting,
  onUpdateTransferSetting,
  onUpdatePref,
  onApplyPreset,
  onClearPreviewCache,
  cacheCleaning,
  onResetFactoryDefaults,
  onSaveNow,
  onSearchChange,
  prefs = {},
  searchQuery = '',
}) {
  const platform = usePlatform(client);
  const [activeSection, setActiveSection] = useState('general');
  const [showResetModal, setShowResetModal] = useState(false);
  const [resetConfirmText, setResetConfirmText] = useState('');
  const resetPanelRef = useRef(null);
  const closeReset = () => {
    setShowResetModal(false);
    setResetConfirmText('');
  };
  useModalFocus(resetPanelRef, { open: showResetModal, onEscape: closeReset });

  const query = searchQuery.trim().toLowerCase();
  const look = query ? APPEARANCE_WORDS.includes(query) : activeSection === 'appearance';
  const knownHostsAvailable = Boolean(client?.knownHosts);
  const matchingFields = visibleFields.filter((field) => fieldMatches(field, query));
  const actions = [
    ...useSettingsActions({ transferSettings, onUpdateTransferSetting, onApplyPreset, onClearPreviewCache, onSaveNow, cacheCleaning }),
    {
      key: 'defaults',
      category: 'general',
      groupBox: 'Start over',
      words: '',
      label: 'Restore default settings',
      help: RESET_HELP,
      control: <Button onClick={() => setShowResetModal(true)} variant="chrome" className="fs-chrome-btn--danger">Restore...</Button>,
    },
  ].filter((item) => item.category && `${item.label} ${item.help} ${item.words} ${item.groupBox}`.toLowerCase().includes(query));
  // The speed choice stands above the numbers it sets.
  const matching = [...actions.filter(({ key }) => key === 'preset'), ...matchingFields, ...actions.filter(({ key }) => key !== 'preset')];
  const categories = ADVANCED_CATEGORIES.filter((item) => (
    !query || item.label.toLowerCase().includes(query) || (look && item.id === 'appearance') || matching.some(({ category }) => category === item.id)));

  const groups = new Map();
  for (const item of query ? matching : matching.filter(({ category }) => category === activeSection)) {
    if (!groups.has(item.groupBox)) groups.set(item.groupBox, []);
    groups.get(item.groupBox).push(item);
  }

  const stores = { desktop: [settings, onUpdateSetting], transfer: [transferSettings, onUpdateTransferSetting], page: [prefs, onUpdatePref] };

  const confirmed = resetConfirmText.trim().toLowerCase() === 'reset';

  return (
    <div className="fs-settings-advanced">
      <nav className="fs-settings-nav" aria-label="Settings pages">
        {categories.map((item) => (
          <Tab
            key={item.id}
            onClick={() => {
              setActiveSection(item.id);
              onSearchChange?.('');
            }}
            variant="settings-nav" active={!query && activeSection === item.id}
            aria-current={!query && activeSection === item.id ? 'page' : undefined}
          >
            {item.label}
          </Tab>
        ))}
      </nav>

      <main className="fs-settings-scroll"><div className="fs-settings-panel">
        {look && (
          <ThemeStudioPanel client={client} themeMode={themeMode} onThemeChanged={(newId) => onThemeModeChange?.(newId)} />
        )}
        {!query && activeSection === 'mcp' && <McpAccessSection client={client} />}

        {[...groups].map(([title, items]) => (
          <SettingsGroup key={title} title={title}>
            {items.map((item) => (item.control
              ? <SettingsRow key={item.key} label={item.label} help={item.help}>{item.control}</SettingsRow>
              : (
                <SettingField key={item.key} field={item} value={stores[item.store][0]?.[item.key]}
                  onChange={(value) => stores[item.store][1](item.key, value)} platform={platform} />
              )))}
          </SettingsGroup>
        ))}
        {!query && activeSection === 'connection' && knownHostsAvailable && <KnownHostsSection client={client} />}
        {groups.size === 0 && query && !look && (
          <p className="fs-settings-empty">
            {categories.length > 0
              ? <>&ldquo;{searchQuery}&rdquo; is a page: open it in the list on the left.</>
              : <>No setting matches &ldquo;{searchQuery}&rdquo;.</>}
          </p>
        )}

      </div></main>

      {showResetModal && createPortal(
        <ModalOverlay
          role="dialog"
          aria-modal="true"
          aria-labelledby="fs-restore-defaults-title"
          variant="overlay"
          onClick={(e) => { if (e.target === e.currentTarget) closeReset(); }}
        >
          <ModalPanel ref={resetPanelRef} variant="card" style={{ width: 440 }}>
            <div className="fs-modal-header"><h3 id="fs-restore-defaults-title">Restore default settings</h3></div>
            <div className="fs-modal-body">
              <div>{RESET_HELP}</div>
              <label>
                Type RESET to confirm
                <Input type="text" value={resetConfirmText} onChange={(e) => setResetConfirmText(e.target.value)} variant="input" autoFocus />
              </label>
            </div>
            <div className="fs-modal-footer">
              <Button onClick={closeReset} variant="chrome">Cancel</Button>
              <Button
                onClick={() => {
                  onResetFactoryDefaults?.();
                  closeReset();
                }}
                disabled={!confirmed}
                variant="chrome" className="fs-chrome-btn--danger"
              >
                Restore defaults
              </Button>
            </div>
          </ModalPanel>
        </ModalOverlay>,
        document.body
      )}
    </div>
  );
}

export default memo(AdvancedSettings);
