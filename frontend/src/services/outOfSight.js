/** Nobody sees the lists: the window is hidden, or Settings or Stats cover it. They are not read again by themselves then. */
export function outOfSight() {
  return document.visibilityState === 'hidden' || document.querySelector('.fs-app-shell > .fs-page') !== null;
}
