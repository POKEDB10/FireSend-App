import { afterEach, expect, it, vi } from 'vitest';
import { desktopClient } from '../client/desktopClient.js';
import { activityLogger } from '../services/activityLogger.js';

afterEach(() => { vi.restoreAllMocks(); });

// Real shape: types/generated/ActivityLogEntry.ts (camelCase), as activity_log_list returns it after the desktopClient unwrap.
const saved = (id, createdAt) => ({ id, category: 'transfer', action: 'upload', subject: `/srv/${id}.txt`, details: null, profileId: 'p1', status: 'ok', createdAt });

it('saved entries keep their time and connection and are listed newest first', async () => {
  const list = vi.spyOn(desktopClient.activityLog, 'list').mockResolvedValue([saved('old', 1700000000000), saved('new', 1700000500000)]);
  await activityLogger.hydrateFromDatabase('p1');
  expect(list).toHaveBeenCalledWith({ profileId: 'p1', limit: 300 });
  const [first, second] = activityLogger.getSnapshot();
  expect(first).toMatchObject({ id: 'new', profileId: 'p1', createdAt: 1700000500000 });
  expect(second).toMatchObject({ id: 'old', profileId: 'p1', createdAt: 1700000000000 });
});
