// @vitest-environment jsdom
import { useState } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { DialogProvider, useDialogs } from '../dialogs/DialogProvider.jsx';

afterEach(cleanup);

function Asker({ kind, options, label = 'Ask' }) {
  const dialogs = useDialogs();
  const [answer, setAnswer] = useState('');
  return (
    <>
      <button type="button" onClick={async () => setAnswer(`got:${JSON.stringify(await dialogs[kind](options))}`)}>{label}</button>
      <output aria-label={label}>{answer}</output>
    </>
  );
}
const open = async (kind, options) => {
  render(<DialogProvider><Asker kind={kind} options={options} /></DialogProvider>);
  fireEvent.click(screen.getByText('Ask'));
  return screen.findByRole('dialog');
};
const answer = (label = 'Ask') => screen.getByLabelText(label).textContent;

it('a prompt starts with its value, answers the typed text on Confirm and null on Cancel', async () => {
  await open('prompt', { title: 'Rename', inputLabel: 'New name', initialValue: 'a.txt', placeholder: 'name' });
  expect(screen.getByText('Rename')).toBeTruthy();
  expect(screen.getByText('New name')).toBeTruthy();
  const field = screen.getByPlaceholderText('name');
  expect(field.value).toBe('a.txt');
  fireEvent.change(field, { target: { value: 'b.txt' } });
  fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
  await waitFor(() => expect(answer()).toBe('got:"b.txt"'));
  expect(screen.queryByRole('dialog')).toBeNull();
  fireEvent.click(screen.getByText('Ask'));
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(answer()).toBe('got:null'));
});

it('a prompt that needs a value keeps Confirm off while the field is blank', async () => {
  await open('prompt', { requireValue: true, confirmLabel: 'Create' });
  const create = screen.getByRole('button', { name: 'Create' });
  expect(create.disabled).toBe(true);
  fireEvent.change(screen.getByRole('textbox'), { target: { value: '   ' } });
  expect(create.disabled).toBe(true);
  fireEvent.change(screen.getByRole('textbox'), { target: { value: 'docs' } });
  expect(create.disabled).toBe(false);
  fireEvent.click(create);
  await waitFor(() => expect(answer()).toBe('got:"docs"'));
});

it('an alert has only OK and answers undefined', async () => {
  await open('alert', { message: 'Export failed' });
  expect(screen.getByText('Notice')).toBeTruthy();
  expect(screen.getByText('Export failed')).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'OK' }));
  await waitFor(() => expect(answer()).toBe('got:undefined'));
});

it('a confirm checkbox starts as given and its state reaches onResolve with the answer', async () => {
  const onResolve = vi.fn();
  await open('confirm', { checkboxLabel: 'Do not ask again', checkboxInitialValue: false, onResolve, cancelLabel: 'Keep' });
  expect(screen.getByText('Confirm Action')).toBeTruthy();
  const box = screen.getByRole('checkbox');
  expect(box.checked).toBe(false);
  fireEvent.click(box);
  fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
  await waitFor(() => expect(answer()).toBe('got:true'));
  expect(onResolve).toHaveBeenCalledWith(true, { value: '', checkboxChecked: true });
});

it('Escape and a click on the backdrop cancel; Enter confirms', async () => {
  const dialog = await open('confirm', {});
  fireEvent.keyDown(dialog, { key: 'Escape' });
  await waitFor(() => expect(answer()).toBe('got:false'));
  fireEvent.click(screen.getByText('Ask'));
  fireEvent.mouseDown((await screen.findByRole('dialog')).parentElement);
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(answer()).toBe('got:false');
  fireEvent.click(screen.getByText('Ask'));
  fireEvent.keyDown(await screen.findByRole('dialog'), { key: 'Enter' });
  await waitFor(() => expect(answer()).toBe('got:true'));
});

it('Enter presses the button that has the focus, which is the confirm button at first', async () => {
  await open('confirm', { confirmLabel: 'Delete', checkboxLabel: 'Do not ask again' });
  await waitFor(() => expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Delete' })));
  const cancel = screen.getByRole('button', { name: 'Cancel' });
  cancel.focus();
  // Not taken by the dialog: the browser presses the button.
  expect(fireEvent.keyDown(cancel, { key: 'Enter' })).toBe(true);
  expect(answer()).toBe('');
  // Held down since before the dialog opened.
  expect(fireEvent.keyDown(screen.getByRole('button', { name: 'Delete' }), { key: 'Enter', repeat: true })).toBe(false);
  expect(answer()).toBe('');
});

it('a second request waits until the first one is answered', async () => {
  render(
    <DialogProvider>
      <Asker kind="alert" options={{ title: 'First' }} label="One" />
      <Asker kind="alert" options={{ title: 'Second' }} label="Two" />
    </DialogProvider>,
  );
  fireEvent.click(screen.getByText('One'));
  fireEvent.click(screen.getByText('Two'));
  await screen.findByText('First');
  expect(screen.queryByText('Second')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'OK' }));
  await screen.findByText('Second');
  expect(answer('One')).toBe('got:undefined');
  fireEvent.click(screen.getByRole('button', { name: 'OK' }));
  await waitFor(() => expect(answer('Two')).toBe('got:undefined'));
});
