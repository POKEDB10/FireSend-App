// @vitest-environment jsdom
import React from 'react';
import { describe, it, expect, beforeEach, vi } from 'vitest';
import '@testing-library/jest-dom/vitest';
import { render, screen, fireEvent, act, waitFor, cleanup } from '@testing-library/react';
import ProfilePicker, { ProfileRow, FolderView } from '../components/ProfilePicker.jsx';
import { desktopClient } from '../client/desktopClient.js';

describe('ProfilePicker Folders & Profiles Suite', () => {
  beforeEach(() => {
    localStorage.clear();
    vi.restoreAllMocks();
  });

  const mockTree = {
    rootFolders: [
      {
        folder: { id: 'f-infra', name: 'Infrastructure', parent_id: null, sort_order: 0, created_at: 100 },
        children: [
          {
            folder: { id: 'f-prod', name: 'Production', parent_id: 'f-infra', sort_order: 0, created_at: 101 },
            children: [],
            profiles: [
              { id: 'p-web-01', name: 'Web Node 01', host: 'web1.prod.lan', username: 'admin', protocol: 'sftp', tags: ['web', 'prod'], folderId: 'f-prod' },
              { id: 'p-db-01', name: 'DB Master', host: 'db1.prod.lan', username: 'postgres', protocol: 'sftp', tags: ['database', 'prod'], folderId: 'f-prod', proxyJump: 'jump.bastion.lan' },
            ],
          },
        ],
        profiles: [],
      },
      {
        folder: { id: 'f-staging', name: 'Staging', parent_id: null, sort_order: 1, created_at: 102 },
        children: [],
        profiles: [
          { id: 'p-stage-01', name: 'Staging API', host: 'api.staging.lan', username: 'deployer', protocol: 'sftp', tags: ['api', 'staging'], folderId: 'f-staging' },
        ],
      },
    ],
    rootProfiles: [
      { id: 'p-root-01', name: 'Personal Lab', host: 'lab.lan', username: 'alex', protocol: 'sftp', tags: ['lab'], folderId: null },
    ],
    totalProfiles: 4,
    allTags: ['api', 'database', 'lab', 'prod', 'staging', 'web'],
  };

  it('a connection behind a jump host says so', () => {
    const profileWithProxy = {
      id: 'p-proxy',
      name: 'Isolated Node',
      host: 'iso.internal',
      username: 'user',
      protocol: 'sftp',
      proxyJump: 'bastion.host',
      tags: ['secure'],
    };

    const { container } = render(
      <ProfileRow
        profile={profileWithProxy}
        isActive={false}
        isConnected={false}
        onClick={() => {}}
      />
    );

    const badge = container.querySelector('.fs-proxy-jump-badge');
    expect(badge).not.toBeNull();
    expect(badge.textContent).toBe('jump host');
    expect(badge.title).toBe('Connects through bastion.host');
  });

  it('a connected row is marked with the accent class and says Connected; a nested row is indented', () => {
    const p = { id: 'p-live', name: 'Live Box', host: 'live.lan', username: 'ops', protocol: 'sftp', tags: [] };
    const { container } = render(<ProfileRow profile={p} isActive={false} isConnected onClick={() => {}} depth={2} />);
    const row = container.querySelector('.fs-profile-row');
    expect(row.classList.contains('fs-profile-row--connected')).toBe(true);
    expect(row.textContent).toContain('Connected');
    expect(row.textContent).not.toMatch(/sftp/i);
    expect(row.querySelector('.fs-profile-row__name').style.paddingLeft).toBe('36px');
  });

  it('supports persistent folder collapse via localStorage', () => {
    const folderNode = {
      folder: { id: 'f-test-collapse', name: 'Test Folder', parent_id: null, sort_order: 0, created_at: 1 },
      children: [],
      profiles: [
        { id: 'p-child', name: 'Child Profile', host: 'child.lan', username: 'root', protocol: 'sftp', tags: [] },
      ],
    };

    const { container, rerender } = render(
      <FolderView
        node={folderNode}
        depth={0}
        activeProfileId=""
        connectedProfileId=""
        onSelectProfile={() => {}}
        filterTag={null}
        searchQuery=""
      />
    );

    expect(screen.getByText('Child Profile')).toBeDefined();

    // Click to collapse
    const header = container.querySelector('.fs-folder-header-row');
    fireEvent.click(header);

    // Profile should now be hidden
    expect(screen.queryByText('Child Profile')).toBeNull();

    // LocalStorage should record collapsed state
    const saved = JSON.parse(localStorage.getItem('firesend_collapsed_folders') || '{}');
    expect(saved['f-test-collapse']).toBe(true);

    // Re-render and confirm it remembers collapsed state
    rerender(
      <FolderView
        node={folderNode}
        depth={0}
        activeProfileId=""
        connectedProfileId=""
        onSelectProfile={() => {}}
        filterTag={null}
        searchQuery=""
      />
    );
    expect(screen.queryByText('Child Profile')).toBeNull();
  });

  it('filters profiles and folders by search query and tag chips', async () => {
    vi.spyOn(desktopClient.presets, 'profileTreeGet').mockResolvedValue(mockTree);
    vi.spyOn(desktopClient.folders, 'list').mockResolvedValue([
      mockTree.rootFolders[0].folder,
      mockTree.rootFolders[0].children[0].folder,
      mockTree.rootFolders[1].folder,
    ]);

    render(<ProfilePicker profiles={[]} value="" onChange={() => {}} />);

    // Open picker
    act(() => {
      window.__openProfilePicker();
    });

    // Wait for tree to load
    await screen.findByText('Web Node 01');
    expect(screen.getByText('DB Master')).toBeDefined();
    expect(screen.getByText('Staging API')).toBeDefined();
    expect(screen.getByText('Personal Lab')).toBeDefined();

    // Filter by tag: prod
    const prodTagChip = screen.getByRole('button', { name: 'prod' });
    fireEvent.click(prodTagChip);
    expect(prodTagChip.getAttribute('aria-pressed')).toBe('true');

    expect(screen.getByText('Web Node 01')).toBeDefined();
    expect(screen.getByText('DB Master')).toBeDefined();
    expect(screen.queryByText('Staging API')).toBeNull();
    expect(screen.queryByText('Personal Lab')).toBeNull();

    // Reset tag filter to All
    const allChip = screen.getByRole('button', { name: 'All' });
    fireEvent.click(allChip);
    expect(allChip.getAttribute('aria-pressed')).toBe('true');
    expect(prodTagChip.getAttribute('aria-pressed')).toBe('false');
    expect(screen.getByText('Staging API')).toBeDefined();

    // Search query: "postgres"
    const searchInput = screen.getByPlaceholderText('Search servers or tags...');
    fireEvent.change(searchInput, { target: { value: 'postgres' } });

    expect(screen.queryByText('Web Node 01')).toBeNull();
    expect(screen.getByText('DB Master')).toBeDefined();
    expect(screen.queryByText('Staging API')).toBeNull();
  });

  it('Move to... moves a profile into another folder through profile_set_folder and reloads the tree', async () => {
    cleanup(); // the tests above leave their pickers in the DOM (this file has no afterEach cleanup)
    const treeGet = vi.spyOn(desktopClient.presets, 'profileTreeGet').mockResolvedValue(mockTree);
    // Real shape: profile_set_folder returns {profileId, folderId}; the client resolves true.
    const setFolder = vi.spyOn(desktopClient.presets, 'profileSetFolder').mockResolvedValue(true);
    const onChange = vi.fn();

    render(<ProfilePicker profiles={[]} value="" onChange={onChange} />);

    act(() => {
      window.__openProfilePicker();
    });

    await screen.findByText('Personal Lab');
    // Rows in folders and at the root both offer it.
    const rowOf = (name) => screen.getByText(name).closest('.fs-profile-row');
    for (const name of ['Web Node 01', 'DB Master', 'Staging API', 'Personal Lab']) expect(rowOf(name).querySelector('.fs-move-to-btn')).not.toBeNull();
    fireEvent.click(rowOf('Web Node 01').querySelector('.fs-move-to-btn'));
    expect(onChange).not.toHaveBeenCalled();
    expect(await screen.findByText('Move "Web Node 01" to...')).toBeDefined();
    const loads = treeGet.mock.calls.length;
    fireEvent.click(screen.getByText('Staging', { selector: '.fs-move-dest-btn span' }));
    await waitFor(() => expect(setFolder).toHaveBeenCalledWith('p-web-01', 'f-staging'));
    await waitFor(() => expect(screen.queryByText('Move "Web Node 01" to...')).toBeNull());
    await waitFor(() => expect(treeGet.mock.calls.length).toBeGreaterThan(loads));
  });

  it('renders 500 profiles and records timing under budget', () => {
    const count = 500;
    const profiles = Array.from({ length: count }, (_, i) => ({
      id: `perf-prof-${i}`,
      name: `Cluster Node ${i}`,
      host: `node-${i}.cluster.internal`,
      username: `user${i}`,
      protocol: 'sftp',
      tags: [i % 2 === 0 ? 'even' : 'odd', `zone-${i % 5}`],
      folderId: `f-${i % 10}`,
    }));

    const start = performance.now();
    const { container } = render(
      <div style={{ maxHeight: 600, overflow: 'auto' }}>
        {profiles.map((p) => (
          <ProfileRow
            key={p.id}
            profile={p}
            isActive={false}
            isConnected={false}
            onClick={() => {}}
            onMoveClick={() => {}}
          />
        ))}
      </div>
    );
    const duration = performance.now() - start;

    const renderedRows = container.querySelectorAll('.fs-profile-row');
    expect(renderedRows.length).toBe(count);
    expect(duration).toBeLessThan(1000);
    console.log(`[PERF] 500-profile render time: ${duration.toFixed(1)}ms`);
  });
});

it.each([['sftp', 'box'], ['webdav-http', 'box WebDAV'], ['s3', 'box S3'], ['ftps-implicit', 'box FTPS'], ['ftp', 'box FTP']])('saved address for %s', (protocol, address) => {
  const { container } = render(<ProfileRow profile={{ id: 'p', host: 'box', protocol }} />);
  expect(container.querySelector('.fs-profile-row__cell').textContent).toBe(address);
});
