// Keyboard for tab rows (role="tablist"): ArrowRight / ArrowLeft move to the next / previous tab and select it,
// Home and End go to the first / last tab. Only the selected tab is in the Tab order (tabIndex 0, the others -1).
export function handleTabListKeyDown(event) {
  const tabs = Array.from(event.currentTarget.querySelectorAll('[role="tab"]:not([disabled])'));
  if (tabs.length === 0) return;
  const last = tabs.length - 1;
  const at = tabs.indexOf(document.activeElement);
  if (at < 0) return;
  const next = {
    ArrowRight: at === last ? 0 : at + 1,
    ArrowLeft: at === 0 ? last : at - 1,
    Home: 0,
    End: last,
  }[event.key];
  if (next === undefined) return;
  event.preventDefault();
  tabs[next].focus();
  tabs[next].click();
}
