import { buttonClass as variantClass } from './buttonVariants.js';
import { INPUT_VARIANTS, SELECT_VARIANTS, TEXTAREA_VARIANTS } from './fieldVariants.js';

// Step A primitives: the native element with its look taken from `variant` (+ `size`).
// Everything else (ref, value, handlers, type, aria-*, data-*, style) passes through unchanged.
export function Input({ variant, size, className, ...rest }) {
  return <input className={variantClass(INPUT_VARIANTS, variant, undefined, size, false, false, false, className)} {...rest} />;
}

export function Textarea({ variant, size, className, ...rest }) {
  return <textarea className={variantClass(TEXTAREA_VARIANTS, variant, undefined, size, false, false, false, className)} {...rest} />;
}

export function Select({ variant, size, className, ...rest }) {
  return <select className={variantClass(SELECT_VARIANTS, variant, undefined, size, false, false, false, className)} {...rest} />;
}
