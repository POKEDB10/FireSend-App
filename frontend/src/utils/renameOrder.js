/**
 * Orders the renames of a batch so that no file gets a name another file of the batch still has: 1 to 2, 2 to 3 runs
 * 2 to 3 first. Files that change names in a circle go through a temporary name.
 * Items: { prefix, original, newName }; `key(item, name)` is equal for names that are the same file.
 */
export function orderRenames(items, key) {
  const waiting = new Map(items.map((item) => [key(item, item.original), item]));
  const ordered = [];
  // What is inside a renamed folder goes first: its path changes with the folder.
  for (const start of [...items].sort((a, b) => b.prefix.length - a.prefix.length)) {
    const own = key(start, start.original);
    if (!waiting.delete(own)) continue;
    const chain = [start];
    for (;;) {
      const last = chain[chain.length - 1];
      const wanted = key(last, last.newName);
      if (last !== start && wanted === own) {
        const temporary = `${last.original}.firesend-rename-${Date.now()}`;
        ordered.push({ ...last, newName: temporary });
        chain.pop();
        chain.unshift({ ...last, original: temporary });
        break;
      }
      const next = waiting.get(wanted);
      if (!next) break;
      waiting.delete(wanted);
      chain.push(next);
    }
    ordered.push(...chain.reverse());
  }
  return ordered;
}
