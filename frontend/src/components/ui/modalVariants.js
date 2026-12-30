// Modal shell looks: each variant emits the class names an existing overlay or panel already uses.
// Step A only: no behavior lives here (no focus trap, Esc, focus restore, roles or aria; those are Stage 4).
export const MODAL_OVERLAY_VARIANTS = {
  overlay: { base: 'fs-modal-overlay' },
};

export const MODAL_PANEL_VARIANTS = {
  card: { base: 'fs-modal-card', size: { lg: 'fs-modal-card--lg' } },
};
