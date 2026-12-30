// st_mode (RemoteEntry.permissions, type bits included) -> ls-style "drwxr-xr-x"; null when the server sent no mode.
// shortcut: setuid / setgid / sticky bits are not shown (no s / t); add them if a server is seen setting them on listings.
export function formatMode(mode) {
  if (mode === null || mode === undefined) return null;
  const kind = { 0o040000: 'd', 0o120000: 'l' }[mode & 0o170000] || '-';
  let out = kind;
  for (let shift = 6; shift >= 0; shift -= 3) {
    const bits = (mode >> shift) & 7;
    out += (bits & 4 ? 'r' : '-') + (bits & 2 ? 'w' : '-') + (bits & 1 ? 'x' : '-');
  }
  return out;
}
