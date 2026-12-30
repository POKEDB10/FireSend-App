// @vitest-environment jsdom
import { createElement } from 'react';
import { cleanup, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import RemoteEditorWorkspace from '../components/RemoteEditorWorkspace.jsx';

vi.mock('../viewers/UniversalViewer.jsx', () => ({ default: () => null }));
vi.mock('../components/AppIcon.jsx', () => ({ default: ({ name }) => createElement('span', null, name) }));
afterEach(cleanup);

it('correctly categorizes file extensions for tabs', () => {
  const icons = {
    'index.html': 'code', 'script.ts': 'code', 'photo.png': 'image', 'song.mp3': 'audio',
    'archive.zip': 'zip', 'video.mp4': 'video', 'unknown.xyz': 'file',
  };
  const tabs = Object.keys(icons).map((name) => ({ tabId: name, name }));
  render(createElement(RemoteEditorWorkspace, { workspace: { tabs, activeTabId: tabs[0].tabId } }));
  for (const [name, icon] of Object.entries(icons)) {
    const tab = screen.getByText(name).closest('[role="tab"]');
    expect(within(tab).getByText(icon)).toBeTruthy();
  }
});
