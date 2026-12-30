// Keyboard for the file-list context menus: the first enabled item takes focus when a menu opens, and the arrow keys,
// Home and End move between enabled items (Escape and outside clicks already close the menus).
const ITEMS = '[role="menuitem"]:not([disabled])';

// The menus pass this as an inline ref, which React calls again on every re-render while the menu is open:
// only the first call (focus still outside the menu) moves focus, so a re-render never pulls it back to the top.
export function focusFirstMenuItem(menu) {
  if (!menu || menu.contains(document.activeElement)) return;
  menu.querySelector(ITEMS)?.focus();
}

export function handleMenuKeyDown(event) {
  const items = Array.from(event.currentTarget.querySelectorAll(ITEMS));
  if (items.length === 0) return;
  const last = items.length - 1;
  const at = items.indexOf(document.activeElement);
  const next = {
    ArrowDown: at < 0 || at === last ? 0 : at + 1,
    ArrowUp: at <= 0 ? last : at - 1,
    Home: 0,
    End: last,
  }[event.key];
  if (next === undefined) return;
  event.preventDefault();
  items[next].focus();
}
