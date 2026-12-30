const byAge = (a, b) => a.rank - b.rank || (a.stamp < b.stamp ? -1 : Number(a.stamp > b.stamp));

/**
 * Removes the oldest rows until `map` holds at most `maxSize`, those that `dropFirst` accepts before all others.
 * Rows without a usable time stay.
 */
export function trimMapToMaxByUpdatedAt(map, maxSize, dropFirst = () => false) {
  const excess = map.size - maxSize;
  if (excess <= 0) return;

  const rows = [];
  let oldest = null;
  for (const [key, item] of map) {
    const stamp = Number(item?.updatedAt ?? item?.completedAt ?? item?.startedAt ?? 0);
    if (!(stamp < Number.POSITIVE_INFINITY)) continue;
    // One row too many is the case for every transfer event: no list, no sort.
    const row = { key, stamp, rank: dropFirst(item) ? 0 : 1 };
    if (excess > 1) rows.push(row);
    else if (!oldest || byAge(row, oldest) < 0) oldest = row;
  }
  if (oldest) map.delete(oldest.key);
  // Array.sort is stable, so rows with the same time go in insertion order.
  rows.sort(byAge);
  for (const { key } of rows.slice(0, excess)) map.delete(key);
}
