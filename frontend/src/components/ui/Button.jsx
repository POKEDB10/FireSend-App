import AppIcon from '../AppIcon.jsx';
import { BUTTON_VARIANTS, ICON_BUTTON_VARIANTS, buttonClass } from './buttonVariants.js';

// Step A primitives: a <button type="button"> whose look comes from `variant` (+ tone/size/active/wide/square).
// Everything else (ref, style, aria-*, title, data-testid, handlers) passes through unchanged.
// Plain function components: React 19 passes `ref` as a prop, and rows render hundreds of these.
export function Button({ variant, tone, size, active, wide, square, className, type = 'button', ...rest }) {
  return <button type={type} className={buttonClass(BUTTON_VARIANTS, variant, tone, size, active, wide, square, className)} {...rest} />;
}

export function IconButton({ variant, tone, size, active, wide, square, className, type = 'button', ...rest }) {
  return <button type={type} className={buttonClass(ICON_BUTTON_VARIANTS, variant, tone, size, active, wide, square, className)} {...rest} />;
}

export function SortButton({ column, sortKey, sortDirection, onSort, children }) {
  const active = column === sortKey;
  return (
    <Button
      className={`fs-sort-header${active ? ' fs-sort-header--active' : ''}`}
      onClick={() => onSort(column)}
      title={active ? (sortDirection === 'asc' ? 'Sorted ascending' : 'Sorted descending') : undefined}
    >
      {children}
      {active && <AppIcon name={sortDirection === 'asc' ? 'chevron-up' : 'chevron-down'} size={12} />}
    </Button>
  );
}
