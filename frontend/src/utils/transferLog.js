export function completedLogEntry(label, message, what = 'Completed') {
  return message
    ? { message: `${what}: ${label} (${message})`, type: 'warn' }
    : { message: `${what}: ${label}`, type: 'ok' };
}
