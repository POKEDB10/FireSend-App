import { buttonClass as variantClass } from './buttonVariants.js';
import { MODAL_OVERLAY_VARIANTS, MODAL_PANEL_VARIANTS } from './modalVariants.js';

// Step A primitives: the overlay and panel <div>s of a modal, with their look from `variant` (and `size`).
// No behavior: no focus trap, Escape, focus restore, role or aria of their own; the call site keeps what it had.
export function ModalOverlay({ variant, className, ...rest }) {
  return <div className={variantClass(MODAL_OVERLAY_VARIANTS, variant, undefined, undefined, false, false, false, className)} {...rest} />;
}

export function ModalPanel({ variant, size, className, ...rest }) {
  return <div className={variantClass(MODAL_PANEL_VARIANTS, variant, undefined, size, false, false, false, className)} {...rest} />;
}
