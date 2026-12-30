// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import ProfilePicker from '../components/ProfilePicker.jsx';

afterEach(cleanup);

const NEW = { id: '', name: 'New connection...', host: '', username: '', compression: null };
const PROD = { id: 'p1', name: 'Prod', host: 'prod.example.com', username: 'deploy', compression: null };

it('the picker shows New connection... without empty brackets, and a saved profile with its host', () => {
  const { rerender } = render(<ProfilePicker profiles={[NEW, PROD]} value="" onChange={vi.fn()} placeholder="New connection..." />);
  expect(screen.getByRole('button', { name: 'New connection...' })).toBeTruthy();
  expect(screen.queryByText(/\(\)/)).toBeNull();
  rerender(<ProfilePicker profiles={[NEW, PROD]} value="p1" onChange={vi.fn()} placeholder="New connection..." />);
  expect(screen.getByRole('button', { name: 'Prod (prod.example.com)' })).toBeTruthy();
});

it('clicking the picker opens the profile list', () => {
  render(<ProfilePicker profiles={[NEW, PROD]} value="" onChange={vi.fn()} placeholder="New connection..." />);
  fireEvent.click(screen.getByRole('button', { name: 'New connection...' }));
  expect(screen.getByPlaceholderText('Search servers or tags...')).toBeTruthy();
});
