import { buttonClass as variantClass } from './buttonVariants.js';
import { TAB_VARIANTS } from './tabVariants.js';

// Step A primitive: a tab button whose look comes from `variant` and `active`.
// It adds no role, aria attribute or keyboard handling: the markup and behaviour are what the call site had.
export function Tab({ variant, active, className, type = 'button', ...rest }) {
  return <button type={type} className={variantClass(TAB_VARIANTS, variant, undefined, undefined, active, false, false, className)} {...rest} />;
}
