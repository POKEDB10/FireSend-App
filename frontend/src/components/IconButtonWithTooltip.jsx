import { memo, useState } from 'react';
import { IconButton } from './ui/Button.jsx';

function IconButtonWithTooltip({
  label,
  onClick,
  disabled = false,
  active = false,
  danger = false,
  children,
  style,
  tooltipPlacement = 'bottom',
  ariaPressed,
}) {
  const [visible, setVisible] = useState(false);

  return (
    <div
      className="fs-viewer-icon"
      onMouseEnter={() => setVisible(true)}
      onMouseLeave={() => setVisible(false)}
      onFocus={() => setVisible(true)}
      onBlur={() => setVisible(false)}
    >
      <IconButton
        type="button"
        title={label}
        aria-label={label}
        aria-pressed={ariaPressed}
        onClick={onClick}
        disabled={disabled}
        className="fs-viewer-icon-button"
        data-active={active}
        data-danger={danger}
        style={style}
      >
        {children}
      </IconButton>

      {visible && !disabled ? (
        <div
          role="tooltip"
          className="fs-viewer-tooltip"
          data-placement={tooltipPlacement}
        >
          {label}
        </div>
      ) : null}
    </div>
  );
}

export default memo(IconButtonWithTooltip);
