// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import ProfilePicker from '../components/ProfilePicker.jsx';
import { desktopClient } from '../client/desktopClient.js';

// Real shape: types/generated/ProfileTree.ts.
const profile = (id, name, host, extra = {}) => ({ id, name, host, username: 'deploy', protocol: 'sftp', tags: [], folderId: null, ...extra });
const tree = {
  rootFolders: [{
    folder: { id: 'f-prod', name: 'Production', parent_id: null, sort_order: 0, created_at: 1 },
    children: [],
    profiles: [profile('p-web', 'Web Node', 'web.example.test', { folderId: 'f-prod', tags: ['prod'] })],
  }],
  rootProfiles: [profile('p-lab', 'Lab Box', 'lab.example.test')],
  totalProfiles: 2,
  allTags: ['prod'],
};
beforeEach(() => {
  localStorage.clear();
  vi.spyOn(desktopClient.presets, 'profileTreeGet').mockResolvedValue(tree);
  vi.spyOn(desktopClient.folders, 'list').mockResolvedValue([]);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function setup(props = {}) {
  const onChange = vi.fn();
  render(<ProfilePicker profiles={[]} value="" onChange={onChange} {...props} />);
  return onChange;
}
const open = async (label = 'Select profile...') => {
  fireEvent.click(screen.getByRole('button', { name: label }));
  await screen.findByText('Web Node');
};
const folderForm = () => screen.getByText('Create new folder').closest('form');
const folderField = () => screen.getByPlaceholderText('Folder name (e.g. Production)');

it('choosing a profile in a folder or at the root reports its id and closes the picker', async () => {
  const onChange = setup();
  await open();
  fireEvent.click(screen.getByText('Web Node'));
  expect(onChange).toHaveBeenLastCalledWith('p-web');
  expect(screen.queryByText('Saved servers')).toBeNull();
  await open();
  fireEvent.click(screen.getByText('Lab Box'));
  expect(onChange).toHaveBeenLastCalledWith('p-lab');
  expect(screen.queryByText('Saved servers')).toBeNull();
});

it('New connection... reports an empty id and closes the picker', async () => {
  const onChange = setup({ value: 'p-lab', profiles: [profile('p-lab', 'Lab Box', 'lab.example.test')] });
  await open('Lab Box (lab.example.test)');
  fireEvent.click(screen.getByText('New connection...'));
  expect(onChange).toHaveBeenCalledWith('');
  expect(screen.queryByText('Saved servers')).toBeNull();
});

it('Close and a click on the backdrop close the picker; a click inside it does not', async () => {
  const onChange = setup();
  await open();
  fireEvent.click(screen.getByText('Saved servers'));
  expect(screen.getByText('Saved servers')).toBeTruthy();
  fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Close' }));
  expect(screen.queryByText('Saved servers')).toBeNull();
  await open();
  fireEvent.click(screen.getByRole('dialog'));
  expect(screen.queryByText('Saved servers')).toBeNull();
  expect(onChange).not.toHaveBeenCalled();
});

it('New folder creates a trimmed top-level folder, closes the form and reloads the tree', async () => {
  const create = vi.spyOn(desktopClient.folders, 'create').mockResolvedValue({ id: 'f-new', name: 'Backups' });
  setup();
  await open();
  fireEvent.click(screen.getByText('New folder'));
  fireEvent.change(folderField(), { target: { value: '  Backups  ' } });
  fireEvent.click(within(folderForm()).getByRole('button', { name: 'Create' }));
  await waitFor(() => expect(desktopClient.presets.profileTreeGet).toHaveBeenCalledTimes(2));
  expect(create).toHaveBeenCalledWith('Backups', null);
  expect(screen.queryByText('Create new folder')).toBeNull();
});

it('Create with a blank name does nothing; Cancel and the backdrop close the form and clear it', async () => {
  const create = vi.spyOn(desktopClient.folders, 'create').mockResolvedValue({});
  setup();
  await open();
  fireEvent.click(screen.getByText('New folder'));
  fireEvent.change(folderField(), { target: { value: '   ' } });
  fireEvent.click(within(folderForm()).getByRole('button', { name: 'Create' }));
  expect(create).not.toHaveBeenCalled();
  expect(folderForm()).toBeTruthy();
  fireEvent.click(within(folderForm()).getByRole('button', { name: 'Cancel' }));
  expect(screen.queryByText('Create new folder')).toBeNull();
  fireEvent.click(screen.getByText('New folder'));
  expect(folderField().value).toBe('');
  fireEvent.change(folderField(), { target: { value: 'Temp' } });
  fireEvent.click(folderForm().parentElement);
  expect(screen.queryByText('Create new folder')).toBeNull();
  fireEvent.click(screen.getByText('New folder'));
  expect(folderField().value).toBe('');
  expect(screen.getByText('Saved servers')).toBeTruthy();
});

it('a failed folder create shows the error, keeps the form, and the error can be dismissed', async () => {
  vi.spyOn(desktopClient.folders, 'create').mockRejectedValue(new Error('Folder name already exists'));
  setup();
  await open();
  fireEvent.click(screen.getByText('New folder'));
  fireEvent.change(folderField(), { target: { value: 'Production' } });
  fireEvent.click(within(folderForm()).getByRole('button', { name: 'Create' }));
  expect((await screen.findByRole('alert')).textContent).toContain('Folder name already exists');
  expect(folderForm()).toBeTruthy();
  fireEvent.click(within(folderForm()).getByRole('button', { name: 'Cancel' }));
  fireEvent.click(screen.getByRole('button', { name: 'Dismiss error' }));
  expect(screen.queryByRole('alert')).toBeNull();
});

it('without a profile tree the picker groups the given profiles by folder and lists their tags', async () => {
  desktopClient.presets.profileTreeGet.mockRejectedValue(new Error('no tree'));
  const onChange = setup({ profiles: [profile('p1', 'Alpha', 'a.example.test', { folderId: 'f1', folderName: 'Team', tags: ['blue'] }), profile('p2', 'Beta', 'b.example.test')] });
  fireEvent.click(screen.getByRole('button', { name: 'Select profile...' }));
  await screen.findByText('Team');
  expect(screen.getByText('Alpha')).toBeTruthy();
  expect(screen.getByRole('button', { name: 'blue' })).toBeTruthy();
  fireEvent.click(screen.getByText('Beta'));
  expect(onChange).toHaveBeenCalledWith('p2');
});

it('renderTrigger replaces the default button, gets the selected profile and opens the picker', async () => {
  setup({
    value: 'p-lab',
    profiles: [profile('p-lab', 'Lab Box', 'lab.example.test')],
    renderTrigger: ({ openPicker, selected, open: isOpen }) => (
      <button type="button" onClick={openPicker}>{`${isOpen ? 'open' : 'closed'}: ${selected?.name || 'none'}`}</button>
    ),
  });
  expect(screen.queryByRole('button', { name: 'Lab Box (lab.example.test)' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'closed: Lab Box' }));
  await screen.findByText('Web Node');
  expect(screen.getByRole('button', { name: 'open: Lab Box' })).toBeTruthy();
});

it('a search shows what it finds inside a closed folder, and Enter opens and closes a folder', async () => {
  const { FolderView } = await import('../components/ProfilePicker.jsx');
  const node = { folder: { id: 'f-closed', name: 'Work' }, children: [], profiles: [{ id: 'p9', name: 'Web server', host: 'web.example.test', username: 'u' }] };
  const { rerender } = render(<FolderView node={node} onSelectProfile={() => {}} />);
  const header = screen.getByRole('button', { name: /Work/ });
  fireEvent.keyDown(header, { key: 'Enter' });
  expect(screen.queryByText('Web server')).toBeNull();
  rerender(<FolderView node={node} onSelectProfile={() => {}} searchQuery="web" />);
  expect(screen.getByText('Web server')).toBeTruthy();
  rerender(<FolderView node={node} onSelectProfile={() => {}} />);
  expect(screen.queryByText('Web server')).toBeNull();
  localStorage.removeItem('firesend_collapsed_folders');
});
