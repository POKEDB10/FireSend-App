const SHOWN = 5;

/**
 * Runs an archive call that refuses to replace files, and asks before it is sent again with `overwrite`.
 * Resolves to null when the user keeps the files.
 *
 * @param {(overwrite: boolean) => Promise<Object>} run
 */
export async function askBeforeReplacing(dialogs, run) {
  try {
    return await run(false);
  } catch (error) {
    if (error?.code !== 'ARCHIVE_TARGET_EXISTS') throw error;
    const replace = await dialogs.confirm({
      title: 'Replace existing files?',
      message: error.message,
      confirmLabel: 'Replace',
      cancelLabel: 'Cancel',
      tone: 'danger',
    });
    return replace ? run(true) : null;
  }
}

/** One log line for what an archive call left out; empty when it left out nothing. */
export function leftOutText(skipped = []) {
  if (!skipped.length) return '';
  const more = skipped.length - SHOWN;
  return `Left out ${skipped.length} item(s): ${skipped.slice(0, SHOWN).join('; ')}${more > 0 ? ` and ${more} more` : ''}`;
}
