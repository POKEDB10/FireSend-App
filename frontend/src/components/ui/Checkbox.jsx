// Step A primitives: the native checkbox / radio input. No look of their own (the app styles neither today);
// everything (ref, checked, onChange, name, value, aria-*, title, style, className) passes through unchanged.
export function Checkbox(props) {
  return <input type="checkbox" {...props} />;
}

export function Radio(props) {
  return <input type="radio" {...props} />;
}
