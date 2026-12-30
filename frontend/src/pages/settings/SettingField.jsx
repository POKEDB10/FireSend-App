import { memo, useState } from 'react';
import NumericStepper from './NumericStepper.jsx';
import { settingRow } from './registry.ts';
import { SETTINGS_FIELDS } from './settingsSchema.js';
import { Switch } from '../../components/ui/Switch.jsx';
import { Input, Select } from '../../components/ui/Input.jsx';

// The theme has its own list (ThemeStudioPanel).
export const visibleFields = SETTINGS_FIELDS.filter(({ key }) => key !== 'themeMode' && ['wired', 'partial'].includes(settingRow(key)?.status));

export function fieldMatches(field, query) {
  return [field.label, field.key, field.help, field.groupBox].some((text) => text?.toLowerCase().includes(query));
}

export function SettingsGroup({ title, children }) {
  return (
    <section role="group" aria-label={title} className="fs-settings-group">
      <h2>{title}</h2>
      {children}
    </section>
  );
}

/** One setting: name and help on the left, the control on the right. `wide` gives a text field more room. */
export function SettingsRow({ label, htmlFor, help, wide = false, children }) {
  return (
    <div className={`fs-settings-row${wide ? ' fs-settings-row--wide' : ''}`}>
      <div>
        {htmlFor ? <label htmlFor={htmlFor}>{label}</label> : <span>{label}</span>}
        {[help].flat().filter(Boolean).map((line, i) => <p key={i}>{line}</p>)}
      </div>
      <div>{children}</div>
    </div>
  );
}

// Two decimals, and two digits of a number below 1: a small limit must not read as 0 (no limit).
const shownNumber = (number) => (number >= 1 ? Math.round(number * 100) / 100 : Number(number.toPrecision(2)));

const TRAY_HELP = 'Needs a system tray (most desktops have one; GNOME needs the AppIndicator extension). Without one, closing minimizes FireSend while transfers run and quits when idle.';

/** A setting from the schema, with the control its type asks for. */
export const SettingField = memo(function SettingField({ field, value, onChange, platform }) {
  const [invalidDraft, setInvalidDraft] = useState(null);
  const id = `set-${field.key}`;
  const error = invalidDraft !== null ? field.validationError : null;
  const help = [
    field.help,
    settingRow(field.key)?.status === 'partial' && 'Used by some kinds of transfer only.',
    field.key === 'closeToTrayWhenIdle' && platform === 'linux' && TRAY_HELP,
    error && <span id={`${id}-error`} role="alert">{error}</span>,
  ];

  let control;
  if (field.type === 'boolean') {
    control = <Switch id={id} checked={Boolean(value ?? field.defaultValue)} onChange={(e) => onChange(e.target.checked)} ariaLabel={field.label} />;
  } else if (field.type === 'number') {
    control = (
      <NumericStepper
        id={id} min={field.min} max={field.max} step={field.step || 1} unit={field.unit} ariaLabel={field.label}
        value={field.factor ? shownNumber((value ?? field.defaultValue) * field.factor) : value ?? field.defaultValue}
        onChange={field.factor ? (shown) => onChange(shown > 0 ? Math.max(1, Math.round(shown / field.factor)) : 0) : onChange}
      />
    );
  } else if (field.type === 'select') {
    control = (
      <Select id={id} value={value ?? field.defaultValue ?? ''} onChange={(e) => onChange(e.target.value)} variant="settings">
        {(field.options || []).map(([option, name]) => <option key={option} value={option}>{name}</option>)}
      </Select>
    );
  } else {
    control = (
      <Input
        id={id}
        type="text"
        placeholder={field.placeholder || ''}
        value={invalidDraft ?? value ?? ''}
        aria-invalid={error ? true : undefined}
        aria-describedby={error ? `${id}-error` : undefined}
        onChange={(e) => {
          const next = e.target.value;
          if (field.validate && !field.validate(next)) {
            setInvalidDraft(next);
            return;
          }
          setInvalidDraft(null);
          onChange(next);
        }}
        variant="settings"
      />
    );
  }
  return <SettingsRow label={field.label} htmlFor={id} help={help}>{control}</SettingsRow>;
});
