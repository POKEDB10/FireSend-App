import { useId, useLayoutEffect, useRef, useState } from 'react';
import { useModalFocus } from '../../hooks/useModalFocus.js';
import { writeSettingsMode } from '../../services/settingsMode.js';
import {
  applyThemeTokens, DENSITIES, getStoredDensity, resolveTheme, saveCustomTheme,
  setDensity, SYSTEM_THEME_ID, systemThemeLabel, THEME_STORAGE_KEY,
} from '../../theme/themeEngine.js';
import FileTypeIcon from '../FileTypeIcon.jsx';
import { Button } from '../ui/Button.jsx';
import { ModalOverlay, ModalPanel } from '../ui/Modal.jsx';
import { Switch } from '../ui/Switch.jsx';
import { profileDefaults } from './profileDefaults.js';
import { SettingsRow } from '../../pages/settings/SettingField.jsx';

const SETUP_DONE_KEY = 'firesend.setup.done.v1';
const TITLES = ['How should FireSend look?', 'How much do you want to see?', "You're set"];
const ACCENTS = [['#fe640b', 'Orange'], ['#ef4444', 'Red'], ['#eab308', 'Yellow'], ['#22c55e', 'Green'], ['#14b8a6', 'Teal'], ['#3b82f6', 'Blue'], ['#8b5cf6', 'Violet'], ['#ec4899', 'Pink']];
const DARK = 'default-dark';
const LIGHT = 'default-light';

export function isFreshInstall() {
  try {
    const storage = window.localStorage;
    return storage.getItem(SETUP_DONE_KEY) === null && storage.getItem(THEME_STORAGE_KEY) === null;
  } catch {
    return false;
  }
}

function moveRadioSelection(event) {
  const direction = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
  if (!direction) return;
  const radios = Array.from(event.currentTarget.querySelectorAll('button[role="radio"]:enabled'));
  const index = radios.indexOf(event.target);
  if (index === -1) return;
  event.preventDefault();
  const next = radios[(index + direction + radios.length) % radios.length];
  next.focus();
  next.click();
}

function ChoiceGroup({ label, className, options, value, onChange, disabled }) {
  return (
    <div role="radiogroup" aria-label={label} className={className} onKeyDown={moveRadioSelection}>
      {options.map(([id, content]) => (
        <Button key={id} className="fs-setup-choice" role="radio" aria-checked={value === id}
          tabIndex={value === id ? 0 : -1} onClick={() => onChange(id)} disabled={disabled}>
          {content}
        </Button>
      ))}
    </div>
  );
}

function WindowSketch({ themeIds }) {
  return (
    <div className="fs-setup-sketch" aria-hidden="true">
      {themeIds.map((id) => {
        const theme = resolveTheme(id);
        return (
          <div className="fs-setup-sketch-window" key={id} style={{ background: theme.surface1 }}>
            <div className="fs-setup-sketch-bar" style={{ background: theme.surface3 }} />
            <div className="fs-setup-sketch-sidebar" style={{ background: id === DARK ? theme.bg : theme.surface2 }} />
            <div className="fs-setup-sketch-lines">
              <div style={{ background: theme.border }} />
              <div style={{ background: theme.border }} />
              <div style={{ background: theme.border }} />
              <div style={{ background: theme.accent }} />
            </div>
          </div>
        );
      })}
    </div>
  );
}

function ListSketch({ density }) {
  const names = ['Documents', 'Downloads', 'Projects', 'notes.txt', 'images.zip', 'config.json'];
  return (
    <span className="fs-setup-list" aria-hidden="true">
      {names.slice(0, density === 'compact' ? 6 : 4).map((name, index) => (
        <span key={name}>
          <FileTypeIcon entryType={index < 3 ? 'dir' : 'file'} name={name} size={14} />
          {name}
        </span>
      ))}
    </span>
  );
}

export default function FirstRunSetup({ client, onThemeChange, onDone }) {
  const [step, setStep] = useState(0);
  const [theme, setTheme] = useState(null);
  const [accent, setAccent] = useState(null);
  const [density, setSpacing] = useState(getStoredDensity);
  const [mode, setMode] = useState(profileDefaults.simple.settingsMode);
  const [tray, setTray] = useState(profileDefaults.simple.closeToTrayWhenIdle);
  const [finishing, setFinishing] = useState(false);
  const panelRef = useRef(null);
  const titleRef = useRef(null);
  const previewWrite = useRef(null);
  const titleId = useId();
  // Setup only runs on a fresh install, where the default look follows the system.
  const appearance = theme ?? profileDefaults.simple.themeMode;
  const base = resolveTheme(appearance);
  const selectedAccent = appearance === SYSTEM_THEME_ID ? null : accent;

  function preview(id, nextAccent, nextDensity) {
    const nextBase = resolveTheme(id);
    applyThemeTokens({ ...nextBase, accent: nextAccent ?? nextBase.accent }, nextDensity);
  }

  async function finish(showTour = false) {
    if (finishing) return;
    setFinishing(true);
    // A failed settings write must not trap the user in setup; the choices still apply locally.
    try {
      await previewWrite.current;
      if (selectedAccent && selectedAccent !== base.accent) {
        const custom = await saveCustomTheme({
          ...base, id: 'custom-my-theme', name: 'My theme', accent: selectedAccent, isCustom: true, isBuiltin: false,
        }, client);
        await onThemeChange(custom.id);
      } else {
        await onThemeChange(appearance);
      }
      await client.settings.set({ closeToTrayWhenIdle: tray });
      await setDensity(density, client);
    } catch {
      // The backend refused a write; Settings shows what was saved.
    }
    writeSettingsMode(mode);
    try {
      window.localStorage.setItem(SETUP_DONE_KEY, '1');
    } catch {
      // Storage can become unavailable after setup opens.
    }
    onDone();
    if (showTour) window.requestAnimationFrame(() => window.dispatchEvent(new CustomEvent('firesend:tour')));
  }

  useModalFocus(panelRef, { onEscape: () => finish() });
  useLayoutEffect(() => {
    titleRef.current?.focus();
  }, [step]);

  return (
    <ModalOverlay variant="overlay">
      <ModalPanel variant="card" className="fs-setup-panel" ref={panelRef}
        role="dialog" aria-modal="true" aria-labelledby={titleId}>
        <header>
          <div className="fs-setup-dim">Step {step + 1} of 3</div>
          <h2 id={titleId} ref={titleRef} tabIndex={-1} className="fs-setup-title">{TITLES[step]}</h2>
        </header>

        {step === 0 && (
          <div className="fs-setup-body">
            <div className="fs-setup-field">
              <div>Appearance</div>
              <ChoiceGroup label="Appearance" className="fs-setup-appearance" disabled={finishing}
                value={[DARK, LIGHT, SYSTEM_THEME_ID].includes(appearance) ? appearance : DARK}
                onChange={(id) => {
                  setTheme(id);
                  previewWrite.current = onThemeChange(id);
                  preview(id, id === SYSTEM_THEME_ID ? null : accent, density);
                }}
                options={[
                  [DARK, <><WindowSketch themeIds={[DARK]} />Dark</>],
                  [LIGHT, <><WindowSketch themeIds={[LIGHT]} />Light</>],
                  [SYSTEM_THEME_ID, <><WindowSketch themeIds={[DARK, LIGHT]} />{systemThemeLabel()}</>],
                ]} />
            </div>
            {appearance !== SYSTEM_THEME_ID && (
              <div className="fs-setup-field">
                <div>Accent colour</div>
                <div className="fs-setup-swatches" role="group" aria-label="Accent colour">
                  {ACCENTS.map(([hex, name]) => (
                    <Button key={hex} className="fs-setup-swatch" aria-label={name} title={name} disabled={finishing}
                      aria-pressed={(accent ?? base.accent) === hex} style={{ '--fs-setup-swatch-colour': hex }}
                      onClick={() => { setAccent(hex); preview(appearance, hex, density); }} />
                  ))}
                </div>
              </div>
            )}
            <div className="fs-setup-field">
              <div>Row spacing</div>
              <ChoiceGroup label="Row spacing" className="fs-setup-spacing" disabled={finishing} value={density}
                onChange={(id) => { setSpacing(id); preview(appearance, selectedAccent, id); }}
                options={[
                  ['standard', <><ListSketch density="standard" />Normal</>],
                  ['compact', <><ListSketch density="compact" />Tight</>],
                ]} />
            </div>
          </div>
        )}

        {step === 1 && (
          <div className="fs-setup-body">
            <ChoiceGroup label="Settings mode" className="fs-setup-modes" value={mode}
              onChange={(id) => { setMode(id); setTray(profileDefaults[id].closeToTrayWhenIdle); }}
              disabled={finishing} options={[
                ['simple', <>Simple<span>The settings most people need. Good if you just want to move files.</span></>],
                ['advanced', <>Advanced<span>Every setting, also for connections, transfers and AI assistants (MCP).</span></>],
              ]} />
            <p className="fs-setup-dim">You can switch at any time at the top of Settings.</p>
            <SettingsRow label="Keep running in the tray when closed" htmlFor={`${titleId}-tray`}>
              <Switch id={`${titleId}-tray`} checked={tray} disabled={finishing} ariaLabel="Keep running in the tray when closed"
                onChange={(e) => setTray(e.target.checked)} />
            </SettingsRow>
          </div>
        )}

        {step === 2 && <p className="fs-setup-body">Want a one-minute look around the window?</p>}

        <footer className="fs-setup-footer">
          {step < 2 && <Button className="fs-setup-skip" disabled={finishing} onClick={() => finish()}>Skip setup</Button>}
          {step > 0 && <Button variant="chrome" disabled={finishing} onClick={() => setStep(step - 1)}>Back</Button>}
          {step < 2 ? (
            <Button variant="chrome" active disabled={finishing} onClick={() => setStep(step + 1)}>Continue</Button>
          ) : (
            <>
              <Button variant="chrome" disabled={finishing} onClick={() => finish()}>Start using FireSend</Button>
              <Button variant="chrome" active disabled={finishing} onClick={() => finish(true)}>Show me around</Button>
            </>
          )}
        </footer>
      </ModalPanel>
    </ModalOverlay>
  );
}
