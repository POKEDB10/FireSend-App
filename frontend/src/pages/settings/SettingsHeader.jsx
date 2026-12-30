import { memo, useEffect, useRef } from 'react';
import AppIcon from '../../components/AppIcon.jsx';
import { IconButton } from '../../components/ui/Button.jsx';
import { Input } from '../../components/ui/Input.jsx';
import { Tab } from '../../components/ui/Tabs.jsx';

const STATUS = { saving: 'Saving...', unsaved: 'Not saved yet', saved: 'Saved' };

export function SettingsHeader({
  mode = 'simple',
  onModeChange,
  searchQuery = '',
  onSearchChange,
  saveStatus = 'idle', // 'idle' | 'saving' | 'unsaved' | 'saved'
  onBack,
}) {
  const searchInputRef = useRef(null);

  // Focus search when pressing '/' — with focus guard so typing '/' inside an input is never captured
  useEffect(() => {
    const handleKeyDown = (e) => {
      if (e.key !== '/') return;
      const activeTag = document.activeElement?.tagName?.toUpperCase();
      if (activeTag === 'INPUT' || activeTag === 'TEXTAREA' || activeTag === 'SELECT' || document.activeElement?.isContentEditable) {
        return;
      }
      e.preventDefault();
      searchInputRef.current?.focus();
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, []);

  return (
    <header className="fs-page-header">
      <h1>Settings</h1>
      <div className="fs-segments" role="radiogroup" aria-label="Settings shown">
        {['simple', 'advanced'].map((id) => (
          <Tab key={id} role="radio" aria-checked={mode === id} variant="dock" active={mode === id} onClick={() => onModeChange(id)}>
            {id === 'simple' ? 'Simple' : 'Advanced'}
          </Tab>
        ))}
      </div>
      <div className="fs-history-search">
        <Input ref={searchInputRef} type="text" aria-label="Search settings" placeholder="Search settings" value={searchQuery} onChange={(e) => onSearchChange(e.target.value)} variant="dock-search" />
        {searchQuery && (
          <IconButton onClick={() => onSearchChange('')} title="Clear search" aria-label="Clear search">
            <AppIcon name="close" size={11} />
          </IconButton>
        )}
      </div>
      <span className="fs-spacer" />
      <span role="status" className="fs-dim">{STATUS[saveStatus]}</span>
      {onBack && (
        <IconButton variant="icon" onClick={onBack} title="Close settings (Esc)" aria-label="Close settings">
          <AppIcon name="close" size={14} />
        </IconButton>
      )}
    </header>
  );
}

export default memo(SettingsHeader);
