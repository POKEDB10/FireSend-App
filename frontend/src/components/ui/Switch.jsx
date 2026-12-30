// The settings toggle switch. Moved verbatim from the two identical local ToggleSwitch components in
// pages/settings/SimpleSettings.jsx and AdvancedSettings.jsx (same markup, same props).
export function Switch({ checked, onChange, ariaLabel, id, disabled }) {
  return (
    <label className="fs-switch-wrap" htmlFor={id}>
      <input
        id={id}
        type="checkbox"
        checked={!!checked}
        disabled={disabled}
        onChange={onChange}
        className="fs-switch-input"
        aria-label={ariaLabel}
      />
      <span className="fs-switch-slider" />
    </label>
  );
}
