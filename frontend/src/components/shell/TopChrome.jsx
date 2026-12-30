import { forwardRef } from 'react';
import AppIcon from '../AppIcon.jsx';
import ProfilePicker from '../ProfilePicker.jsx';
import { BUILTIN_THEMES, getCustomThemes, resolveThemeId, SYSTEM_THEME_ID, systemThemeLabel } from '../../theme/themeEngine.js';
import { Button, IconButton } from '../ui/Button.jsx';
import { Select } from '../ui/Input.jsx';
import { Tab } from '../ui/Tabs.jsx';

const TopChrome = forwardRef(function TopChrome({
  creds,
  profiles = [],
  themeMode,
  onThemeModeChange,
  onRefreshRemote,
  onRefreshLocal,
  activeView = 'workbench',
  onNavigateView,
  onDisconnect,
  onSelectProfile,
  sidebarOpen,
  onToggleSidebar,
  onOpenCommandPalette,
}, ref) {
  const connected = !!creds;
  const activeProfileId = creds?.profileId || '';
  const activeProfile = profiles.find((profile) => profile.id === activeProfileId);
  const customThemes = getCustomThemes();
  const activeThemeId = resolveThemeId(themeMode);

  return (
    <header ref={ref} className="fs-top-chrome fs-top-chrome--toolbar">
      <div className="fs-app-toolbar">
        {/* With the connection panel on screen all of this is in it. */}
        <div className="fs-toolbar-left">{!sidebarOpen && <>
          {onToggleSidebar && (
            <IconButton
              variant="toolbar"
              onClick={onToggleSidebar}
              title="Show the sidebar"
              aria-label="Show the sidebar"
            >
              <AppIcon name="menu" size={14} />
            </IconButton>
          )}

          <div
            className="fs-toolbar-connection"
            data-tour="profile-switcher"
          >
            <ProfilePicker
              profiles={profiles}
              value={activeProfileId}
              connectedProfileId={connected ? activeProfileId : ''}
              placeholder="Profiles"
              onChange={(profileId) => onSelectProfile?.(profileId)}
              renderTrigger={({ openPicker }) => (
                <Button
                  onClick={openPicker}
                  variant="toolbar-connection"
                  title={connected ? `Connected to ${activeProfile?.name || creds.host}. Click to switch.` : 'Click to select profile or new connection'}
                >
                  <span
                    role="img" aria-label={connected ? 'Connected' : 'Disconnected'}
                    className={`fs-toolbar-status-dot${connected ? ' fs-toolbar-status-dot--online' : ''}`}
                  />
                  <span className="fs-toolbar-connection-name">
                    {connected
                      ? (activeProfile?.name || `${creds.username}@${creds.host}`)
                      : 'Profiles'}
                  </span>
                  <AppIcon name="chevron-down" size={12} />
                </Button>
              )}
            />
            {connected && (
              <IconButton
                variant="icon"
                onClick={onDisconnect}
                title="Disconnect"
                aria-label="Disconnect"
              >
                <AppIcon name="x" size={12} />
              </IconButton>
            )}
          </div>
        </>}</div>

        <div className="fs-toolbar-center">
          <nav className="fs-toolbar-view-nav" data-tour="view-nav" aria-label="Main views">
            {[
              ['workbench', 'Workbench'],
              ['settings', 'Settings'],
              ['stats', 'Stats'],
            ].map(([id, label]) => (
              <Tab
                key={id}
                variant="view-nav" active={activeView === id}
                aria-current={activeView === id ? 'page' : undefined}
                onClick={() => onNavigateView?.(id)}

              >
                {label}
              </Tab>
            ))}
          </nav>
        </div>

        <div className="fs-toolbar-right">
          <Button
            variant="toolbar"
            data-tour="quick-command"
            onClick={onOpenCommandPalette}
            title="Find a command, connection or folder"
          >
            Search (Ctrl+K)
          </Button>

          <Select
            variant="toolbar-theme"
            value={activeThemeId}
            onChange={(event) => {
              if (event.target.value === '__open_theme_studio__') {
                onNavigateView?.('settings');
                return;
              }
              onThemeModeChange?.(event.target.value);
            }}
            title="Choose or edit the theme"
            aria-label="Theme Selection"
          >
            <option value={SYSTEM_THEME_ID}>{systemThemeLabel()}</option>
            <optgroup label="Built-in Presets">
              {BUILTIN_THEMES.map((t) => (
                <option key={t.id} value={t.id}>
                  {t.name}
                </option>
              ))}
            </optgroup>
            {customThemes.length > 0 && (
              <optgroup label="Custom Themes">
                {customThemes.map((t) => (
                  <option key={t.id} value={t.id}>
                    {t.name}
                  </option>
                ))}
              </optgroup>
            )}
            <option value="__open_theme_studio__">Theme Studio...</option>
          </Select>

          <IconButton
            variant="icon"
            onClick={() => { onRefreshLocal?.(); onRefreshRemote?.(); }}
            aria-label="Refresh both lists" title="Refresh both lists"
          >
            <AppIcon name="refresh" size={16} />
          </IconButton>
        </div>
      </div>
    </header>
  );
});

export default TopChrome;
