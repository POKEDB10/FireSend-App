import { useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import AppIcon from '../AppIcon.jsx';
import ThemePreview from './ThemePreview.jsx';
import { Button, IconButton } from '../ui/Button.jsx';
import { Input, Select } from '../ui/Input.jsx';
import { ModalOverlay, ModalPanel } from '../ui/Modal.jsx';
import { useModalFocus } from '../../hooks/useModalFocus.js';
import { applyThemeTokens, cleanPicture, deriveTheme, getContrastRatio, normalizeHex, pictureLayout, readableOn } from '../../theme/themeEngine.js';
import { readPicture } from '../../theme/ownPicture.js';

const BACKGROUNDS = {
  dark: ['#1a1a1a', '#0f1115', '#161a22', '#0e1618', '#17131c', '#1b1713'],
  light: ['#ffffff', '#f7f7f5', '#f4f6f9', '#faf7f2', '#eef9f8', '#f6f1f7'],
};
const ACCENTS = ['#fe640b', '#ef4444', '#eab308', '#22c55e', '#39c5bb', '#3b82f6', '#8b5cf6', '#ec4899'];
// name of the colour, what it is called, and the colour it has to be readable on.
const GROUPS = [
  ['Backgrounds', [
    ['bg', 'File lists'], ['surface1', 'Bars and dialogs'], ['surface2', 'Headers'], ['surface3', 'Fields and buttons'],
  ]],
  ['Text and lines', [
    ['text', 'Main text', 'bg', 4.5], ['textSecondary', 'Second text', 'surface2', 4.5], ['textMuted', 'Hints in fields', 'surface1', 3], ['border', 'Outlines'],
  ]],
  ['Signals', [
    ['accent', 'Accent', 'bg', 4.5], ['accentSecondary', 'Second accent', 'bg', 3], ['success', 'Good', 'bg', 4.5], ['warning', 'Careful', 'bg', 4.5], ['danger', 'Error', 'bg', 4.5],
  ]],
];
const COLOUR_NAMES = Object.fromEntries(GROUPS.flatMap(([, rows]) => rows));

function Radios({ label, options, value, onChange }) {
  const name = useId();
  return (
    <div className="fs-theme-maker__row" role="radiogroup" aria-label={label}>
      <span>{label}</span>
      <div>
        {options.map(([id, text]) => (
          <label key={id}><input type="radio" name={name} checked={id === value} onChange={() => onChange(id)} />{text}</label>
        ))}
      </div>
    </div>
  );
}

function Swatches({ label, colors, value, onChange, children }) {
  return (
    <div className="fs-theme-maker__row" role="group" aria-label={label}>
      <span>{label}</span>
      <div>
        {colors.map((hex) => (
          <button type="button" key={hex} className="fs-theme-maker__swatch" aria-label={hex} title={hex}
            aria-pressed={value.toLowerCase() === hex} style={{ background: hex }} onClick={() => onChange(hex)} />
        ))}
        <span className="fs-theme-maker__pair">{children}</span>
      </div>
    </div>
  );
}

function Percent({ label, value, min = 0, max = 100, onChange, draft, setDraft }) {
  return (
    <div className="fs-theme-maker__row">
      <span>{label}</span>
      <div>
        <input type="range" aria-label={label} min={min} max={max} value={value}
          onChange={(event) => onChange(event.target.valueAsNumber)} />
        <span className="fs-theme-maker__pair">
          <Input variant="input" type="number" aria-label={`${label} percent`} min={min} max={max} value={draft?.label === label ? draft.text : value}
            onBlur={() => setDraft(null)} onChange={(event) => {
              setDraft({ label, text: event.target.value });
              if (Number.isFinite(event.target.valueAsNumber)) onChange(event.target.valueAsNumber);
            }} />%
        </span>
      </div>
    </div>
  );
}

function hexValue(raw, allowShort = false) {
  const trimmed = raw.trim();
  if (!allowShort && /^#?[0-9a-f]{3}$/i.test(trimmed)) return '';
  return normalizeHex(trimmed.startsWith('#') ? trimmed : `#${trimmed}`, '');
}

export default function ThemeEditorDialog({ initial, original, density, themes, onClose, onSave }) {
  const id = useId();
  const panelRef = useRef(null);
  const fileRef = useRef(null);
  const [level, setLevel] = useState('simple');
  const [history, setHistory] = useState(() => ({ past: [], theme: initial, future: [] }));
  const [hexDrafts, setHexDrafts] = useState({});
  const [draft, setDraft] = useState(null);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const { theme, past, future } = history;
  const picture = cleanPicture(theme.picture);
  const layout = picture && pictureLayout(picture);
  const kind = picture ? 'own' : 'none';

  useLayoutEffect(() => {
    applyThemeTokens(theme, density);
  }, [theme, density]);

  function cancel() {
    if (saving) return;
    applyThemeTokens(original, density);
    onClose();
  }
  useModalFocus(panelRef, { onEscape: cancel });

  function change(patch, drag) {
    if (Object.entries(patch).every(([key, value]) => theme[key] === value)) return;
    // One step back for a drag over the colour field or the slider, not one per pixel.
    const keys = drag ?? Object.keys(patch).join();
    setHistory((h) => ({
      past: h.lastKeys === keys && (drag || Date.now() - h.at < 800) ? h.past : [...h.past, h.theme].slice(-50),
      theme: { ...h.theme, ...patch }, future: [], lastKeys: keys, at: Date.now(),
    }));
  }

  function step(redo) {
    setDraft(null);
    setHistory(({ past, theme, future }) => {
      if (redo ? !future.length : !past.length) return { past, theme, future };
      return redo
        ? { past: [...past, theme], theme: future[0], future: future.slice(1) }
        : { past: past.slice(0, -1), theme: past.at(-1), future: [theme, ...future] };
    });
  }

  function handleKeys(event) {
    if (saving || !event.ctrlKey || event.target.matches('input[type="text"]')) return;
    const key = event.key.toLowerCase();
    if (key !== 'z' && key !== 'y') return;
    event.preventDefault();
    event.stopPropagation();
    step(key === 'y' || event.shiftKey);
  }

  function setColour(key, value) {
    setHexDrafts(({ [key]: _old, ...rest }) => rest);
    change(level === 'simple' && key === 'bg'
      ? deriveTheme({ bg: value, accent: theme.accent })
      : { [key]: value });
  }

  function colourFields(key, label) {
    const simple = level === 'simple';
    const raw = hexDrafts[key] ?? theme[key];
    function finish() {
      const hex = hexValue(raw, true);
      if (hexDrafts[key] !== undefined && hex) setColour(key, hex);
    }
    return <>
      <input type="color" aria-label={simple ? `Other ${label.toLowerCase()}` : label} title="Any colour"
        value={normalizeHex(theme[key])} onChange={(event) => setColour(key, event.target.value)} />
      <Input variant="input" type="text" aria-label={simple ? `${label} code` : label} aria-invalid={!hexValue(raw)} value={raw}
        onBlur={finish} onKeyDown={(event) => { if (event.key === 'Enter') finish(); }}
        onChange={(event) => {
          const text = event.target.value;
          const hex = hexValue(text);
          if (hex) setColour(key, hex);
          else setHexDrafts((drafts) => ({ ...drafts, [key]: text }));
        }} />
    </>;
  }

  function updatePicture(patch, drag) {
    const next = cleanPicture({ ...picture, ...patch });
    if (Object.keys(patch).some((key) => next[key] !== picture[key])) change({ picture: next }, drag);
  }

  function startFrom(source) {
    setHexDrafts({});
    const { name: _name, ...colours } = themes.find((item) => item.id === source);
    change({ ...colours, picture: colours.picture, id: theme.id, isCustom: theme.isCustom, isBuiltin: undefined, source });
  }

  function choosePicture(next) {
    if (next === 'none') change({ picture: undefined });
    else fileRef.current.click();
  }

  async function ownPicture(event) {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    setError('');
    try {
      change({ picture: { strength: 25, place: 'fill', ...picture, src: await readPicture(file) } });
    } catch (err) {
      setError(err.message);
    }
  }

  async function save() {
    setSaving(true);
    setError('');
    const { source: _source, ...kept } = theme;
    try {
      await onSave({ ...kept, name: theme.name.trim() || 'My theme', id: initial.isCustom ? initial.id : undefined });
    } catch (err) {
      setError(err.message);
      setSaving(false);
    }
  }

  const tooLow = (key, on, needed) => on && getContrastRatio(theme[key], theme[on]) < needed;
  const fixButton = (key, on, needed) => (
    <Button variant="chrome" onClick={() => setColour(key, readableOn(theme[key], theme[on], needed))}>Fix</Button>
  );

  return createPortal(
    <ModalOverlay variant="overlay">
      <ModalPanel variant="card" className="fs-theme-maker" ref={panelRef} role="dialog" aria-modal="true"
        aria-labelledby={`${id}-title`} onKeyDown={handleKeys}>
        <div className="fs-modal-header">
          <h3 id={`${id}-title`}>{initial.isCustom ? 'Change theme' : 'Make a theme'}</h3>
          <div className="fs-segments" role="group" aria-label="Choices shown">
            {[['simple', 'Simple'], ['advanced', 'All colours']].map(([key, name]) => (
              <Button key={key} variant="chrome" active={level === key} aria-pressed={level === key} onClick={() => setLevel(key)}>{name}</Button>
            ))}
          </div>
          <span className="fs-spacer" />
          <IconButton variant="icon" aria-label="Close" title="Close" disabled={saving} onClick={cancel}><AppIcon name="close" size={14} /></IconButton>
        </div>
        <div className="fs-theme-maker__body" inert={saving}>
          <div className="fs-theme-maker__choices">
            {level === 'simple' ? <>
              <label className="fs-theme-maker__row">
                <span>Name</span>
                <Input variant="input" type="text" maxLength={40} value={theme.name} onChange={(event) => change({ name: event.target.value })} />
              </label>
              <label className="fs-theme-maker__row">
                <span>Start from</span>
                <Select variant="select" value={theme.source ?? ''} onChange={(event) => startFrom(event.target.value)}>
                  {!theme.source && <option value="" disabled>Choose a theme</option>}
                  {themes.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}
                </Select>
              </label>
              <Radios label="Kind" options={[['dark', 'Dark'], ['light', 'Light']]} value={theme.mode}
                onChange={(mode) => setColour('bg', BACKGROUNDS[mode][0])} />
              <Swatches label="Background" colors={BACKGROUNDS[theme.mode]} value={theme.bg} onChange={(bg) => setColour('bg', bg)}>
                {colourFields('bg', 'Background')}
              </Swatches>
              <Swatches label="Accent" colors={ACCENTS} value={theme.accent} onChange={(accent) => setColour('accent', accent)}>
                {colourFields('accent', 'Accent')}
              </Swatches>
              {tooLow('accent', 'bg', 4.5) && (
                <div className="fs-theme-maker__row" role="status">
                  <span />
                  <div className="fs-result-warn">This accent is hard to read on the background. {fixButton('accent', 'bg', 4.5)}</div>
                </div>
              )}
              <Radios label="Picture" options={[['none', 'None'], ['own', kind === 'own' ? 'Your own' : 'Your own...']]} value={kind} onChange={choosePicture} />
              <input ref={fileRef} type="file" accept="image/png,image/jpeg,image/webp" aria-label="Picture file" hidden tabIndex={-1} onChange={ownPicture} />
              {picture && <>
                <div className="fs-theme-maker__row"><span /><div><Button variant="chrome" onClick={() => fileRef.current.click()}>Choose another picture...</Button></div></div>
                <label className="fs-theme-maker__row">
                  <span>Strength</span>
                  <input type="range" min={0} max={60} value={picture.strength} onChange={(event) => updatePicture({ strength: event.target.valueAsNumber })} />
                </label>
                <label className="fs-theme-maker__row">
                  <span>Show</span>
                  <Select variant="select" value={layout.fit} onChange={(event) => updatePicture({ fit: event.target.value })}>
                    <option value="cover">Fill the window</option>
                    <option value="contain">Fit inside</option>
                    <option value="tile">Repeat</option>
                    <option value="size">One picture</option>
                  </Select>
                </label>
                {['tile', 'size'].includes(layout.fit) && (
                  <Percent label="Size" draft={draft} setDraft={setDraft} min={5} max={300} value={layout.size} onChange={(size) => updatePicture({ fit: layout.fit, size })} />
                )}
                <Percent label="Across" draft={draft} setDraft={setDraft} value={layout.x} onChange={(x) => updatePicture({ x })} />
                <Percent label="Down" draft={draft} setDraft={setDraft} value={layout.y} onChange={(y) => updatePicture({ y })} />
                <div className="fs-theme-maker__row"><span /><div>
                  <Button variant="chrome" onClick={() => updatePicture({ x: 50, y: 50 })}>Centre</Button>
                </div></div>
              </>}
            </> : GROUPS.map(([title, rows]) => (
              <section key={title}>
                <h4>{title}</h4>
                {rows.map(([key, label, on, needed]) => {
                  return (
                    <div key={key} className="fs-theme-maker__row fs-theme-maker__colour">
                      <span>{label}</span>
                      <div>
                        {colourFields(key, label)}
                        {tooLow(key, on, needed) ? <><span className="fs-result-warn">hard to read, {getContrastRatio(theme[key], theme[on])} of {needed}</span>{fixButton(key, on, needed)}</>
                          : on && <small title={`Contrast on "${COLOUR_NAMES[on]}"; at least ${needed}:1 is readable`}>contrast {getContrastRatio(theme[key], theme[on])}:1</small>}
                        {theme[key] !== initial[key] && <Button variant="chrome" aria-label={`Undo ${label}`} title={`Back to ${initial[key]}`} onClick={() => setColour(key, initial[key])}>Reset</Button>}
                      </div>
                    </div>
                  );
                })}
              </section>
            ))}
          </div>
          <ThemePreview theme={theme} large onMove={updatePicture} />
        </div>
        <div className="fs-modal-footer">
          <Button variant="chrome" onClick={() => step(false)} disabled={saving || !past.length}>Undo</Button>
          <Button variant="chrome" onClick={() => step(true)} disabled={saving || !future.length}>Redo</Button>
          <span className="fs-spacer">{error && <span role="alert" className="fs-result-error">{error}</span>}</span>
          <Button variant="chrome" disabled={saving} onClick={cancel}>Cancel</Button>
          <Button variant="chrome" active disabled={saving || Object.keys(hexDrafts).length > 0} onClick={save}>{saving ? 'Saving...' : 'Save and use'}</Button>
        </div>
      </ModalPanel>
    </ModalOverlay>,
    document.body,
  );
}
