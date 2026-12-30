import React, { memo, useState } from 'react';
import { Button } from '../../components/ui/Button.jsx';
import { Input } from '../../components/ui/Input.jsx';

export function NumericStepper({
  value,
  onChange,
  min = 0,
  max = 1000000,
  step = 1,
  unit = '',
  id,
  ariaLabel,
  disabled = false,
}) {
  const numValue = Number(value ?? min ?? 0);
  // The text while it is typed. Only a number the setting can hold is passed on: an empty field or a fraction made the
  // whole save fail, and one out of range was stored as another number than the one shown.
  const [draft, setDraft] = useState(null);
  const whole = (number) => Number.isInteger(step) ? Math.round(number) : number;
  const fits = (number) => number >= min && number <= max && number === whole(number);
  const invalid = draft !== null && (draft === '' || !fits(Number(draft)));

  const finishTyping = () => {
    if (invalid && draft !== '') onChange(Math.min(max, Math.max(min, whole(Number(draft)))));
    setDraft(null);
  };

  const handleDecrement = (e) => {
    e.preventDefault();
    if (disabled) return;
    const next = Math.max(min, Math.round((numValue - step) * 100) / 100);
    onChange(next);
  };

  const handleIncrement = (e) => {
    e.preventDefault();
    if (disabled) return;
    const next = Math.min(max, Math.round((numValue + step) * 100) / 100);
    onChange(next);
  };

  return (
    <div className="fs-stepper-wrap">
      <Button
        variant="stepper" className="fs-stepper-btn--minus"
        onClick={handleDecrement}
        disabled={disabled || (min !== undefined && numValue <= min)}
        title={`Decrease by ${step}`}
        aria-label={`Decrease by ${step}`}
      >
        −
      </Button>
      <Input
        id={id}
        type="number"
        min={min}
        max={max}
        step={step}
        value={draft ?? value ?? ''}
        disabled={disabled}
        aria-invalid={invalid || undefined}
        onChange={(e) => {
          const text = e.target.value;
          setDraft(text);
          if (text !== '' && fits(Number(text))) onChange(Number(text));
        }}
        onBlur={finishTyping}
        variant="stepper"
        aria-label={ariaLabel}
      />
      <Button
        variant="stepper" className="fs-stepper-btn--plus"
        onClick={handleIncrement}
        disabled={disabled || (max !== undefined && numValue >= max)}
        title={`Increase by ${step}`}
        aria-label={`Increase by ${step}`}
      >
        +
      </Button>
      {unit ? <span className="fs-stepper-unit">{unit}</span> : null}
    </div>
  );
}

export default memo(NumericStepper);
