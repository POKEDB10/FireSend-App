// @vitest-environment jsdom
import { createElement, createRef } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render } from '@testing-library/react';
import { Button, IconButton } from '../components/ui/Button.jsx';
import { Input, Select, Textarea } from '../components/ui/Input.jsx';
import { Checkbox, Radio } from '../components/ui/Checkbox.jsx';
import { Switch } from '../components/ui/Switch.jsx';
import { Tab } from '../components/ui/Tabs.jsx';
import { ModalOverlay, ModalPanel } from '../components/ui/Modal.jsx';
import { BUTTON_VARIANTS, ICON_BUTTON_VARIANTS, buttonClass as rawButtonClass } from '../components/ui/buttonVariants.js';

const buttonClass = (table, { variant, tone, size, active, wide, square, className } = {}) =>
  rawButtonClass(table, variant, tone, size, active, wide, square, className);

describe('buttonClass', () => {
  it('emits the existing class names for a variant and its modifiers', () => {
    expect(buttonClass(BUTTON_VARIANTS, { variant: 'chrome' })).toBe('fs-chrome-btn');
    expect(buttonClass(BUTTON_VARIANTS, { variant: 'chrome', active: true, className: 'fs-btn-repair' }))
      .toBe('fs-chrome-btn fs-chrome-btn--active fs-btn-repair');
    expect(buttonClass(BUTTON_VARIANTS, { variant: 'viewer', tone: 'primary' })).toBe('fs-viewer-button fs-viewer-button--primary');
    expect(buttonClass(ICON_BUTTON_VARIANTS, { variant: 'icon', tone: 'success', wide: true }))
      .toBe('fs-icon-btn fs-icon-btn--success fs-icon-btn--wide');
  });

  it('adds no class without a variant and ignores modifiers a variant does not define', () => {
    expect(buttonClass(BUTTON_VARIANTS, {})).toBeUndefined();
    expect(buttonClass(BUTTON_VARIANTS, { className: 'x' })).toBe('x');
    expect(buttonClass(BUTTON_VARIANTS, { variant: 'toolbar', active: true, tone: 'primary' })).toBe('fs-toolbar-button');
  });

  it('rejects an unknown variant', () => {
    expect(() => buttonClass(BUTTON_VARIANTS, { variant: 'nope' })).toThrow(/unknown button variant/);
  });
});

// Prop forwarding: the primitives must not swallow anything a raw <button> received.
describe.each([['Button', Button], ['IconButton', IconButton]])('%s forwards props', (_name, Component) => {
  const el = (props, children = 'x') => createElement(Component, props, children);
  afterEach(cleanup);

  it('passes ref, handlers and arbitrary attributes to the <button>', () => {
    const ref = createRef();
    const handlers = { onClick: vi.fn(), onMouseDown: vi.fn(), onKeyDown: vi.fn(), onDoubleClick: vi.fn(), onContextMenu: vi.fn(), onFocus: vi.fn() };
    const { container } = render(el({
      ref, ...handlers,
      'data-testid': 't', 'data-tour': 'x', 'aria-label': 'Label', 'aria-pressed': 'true', title: 'Title', tabIndex: -1, draggable: true,
      id: 'b1', name: 'n', style: { padding: 'var(--fs-space-4)' }, className: 'extra',
    }, 'child'));
    const button = container.querySelector('button');
    expect(ref.current).toBe(button);
    fireEvent.click(button); fireEvent.mouseDown(button); fireEvent.keyDown(button, { key: 'Enter' });
    fireEvent.doubleClick(button); fireEvent.contextMenu(button); fireEvent.focus(button);
    for (const h of Object.values(handlers)) expect(h).toHaveBeenCalledTimes(1);
    expect(button.getAttribute('data-testid')).toBe('t');
    expect(button.getAttribute('data-tour')).toBe('x');
    expect(button.getAttribute('aria-label')).toBe('Label');
    expect(button.getAttribute('aria-pressed')).toBe('true');
    expect(button.getAttribute('title')).toBe('Title');
    expect(button.tabIndex).toBe(-1);
    expect(button.draggable).toBe(true);
    expect(button.id).toBe('b1');
    expect(button.name).toBe('n');
    expect(button.style.padding).toBe('var(--fs-space-4)');
    expect(button.className).toBe('extra');
    expect(button.textContent).toBe('child');
  });

  it('defaults to type="button", keeps an explicit type, and forwards disabled', () => {
    const onClick = vi.fn();
    const { container, rerender } = render(el({ onClick, disabled: true }));
    const button = container.querySelector('button');
    expect(button.type).toBe('button');
    expect(button.disabled).toBe(true);
    fireEvent.click(button);
    expect(onClick).not.toHaveBeenCalled();
    rerender(el({ type: 'submit' }));
    expect(container.querySelector('button').type).toBe('submit');
  });
});

// Field primitives: same contract, on <input> / <textarea> / <select>.
describe.each([['Input', Input, 'input'], ['Textarea', Textarea, 'textarea'], ['Select', Select, 'select']])('%s forwards props', (_name, Component, tag) => {
  afterEach(cleanup);

  it('passes ref, handlers, value and arbitrary attributes to the native element', () => {
    const ref = createRef();
    const handlers = { onChange: vi.fn(), onKeyDown: vi.fn(), onFocus: vi.fn(), onBlur: vi.fn(), onPaste: vi.fn(), onContextMenu: vi.fn() };
    const children = tag === 'select' ? [createElement('option', { key: 'a', value: 'a' }, 'A'), createElement('option', { key: 'b', value: 'b' }, 'B')] : undefined;
    const { container } = render(createElement(Component, {
      ref, ...handlers, value: 'a',
      'data-testid': 't', 'aria-label': 'Label', 'aria-invalid': 'true', title: 'Title', tabIndex: 2, id: 'f1', name: 'n',
      disabled: false, required: true, autoFocus: false, style: { padding: 'var(--fs-space-4)' }, className: 'extra',
      ...(tag === 'select' ? {} : { placeholder: 'ph', readOnly: false, spellCheck: false, maxLength: 9 }),
    }, children));
    const el = container.querySelector(tag);
    expect(ref.current).toBe(el);
    expect(el.value).toBe('a');
    fireEvent.change(el, { target: { value: 'b' } }); fireEvent.keyDown(el, { key: 'a' }); fireEvent.focus(el); fireEvent.blur(el);
    fireEvent.paste(el); fireEvent.contextMenu(el);
    for (const h of Object.values(handlers)) expect(h).toHaveBeenCalledTimes(1);
    expect(el.getAttribute('data-testid')).toBe('t');
    expect(el.getAttribute('aria-label')).toBe('Label');
    expect(el.getAttribute('aria-invalid')).toBe('true');
    expect(el.getAttribute('title')).toBe('Title');
    expect(el.tabIndex).toBe(2);
    expect(el.id).toBe('f1');
    expect(el.name).toBe('n');
    expect(el.required).toBe(true);
    expect(el.style.padding).toBe('var(--fs-space-4)');
    expect(el.className).toBe('extra');
    if (tag !== 'select') { expect(el.placeholder).toBe('ph'); expect(el.maxLength).toBe(9); expect(el.getAttribute('spellcheck')).toBe('false'); }
  });
});

describe('field variants', () => {
  afterEach(cleanup);

  it('emit the existing class names and keep type, checked and disabled', () => {
    const { container } = render(createElement('div', null,
      createElement(Input, { variant: 'input', size: 'lg', type: 'password', disabled: true, readOnly: true, defaultValue: '' }),
      createElement(Input, { variant: 'settings', className: 'fs-settings-input--text', defaultValue: '' }),
      createElement(Select, { variant: 'settings', defaultValue: '' }),
      createElement(Input, { defaultValue: '' })));
    const [a, b, c] = container.querySelectorAll('input');
    expect(a.className).toBe('fs-input fs-input--lg');
    expect(a.type).toBe('password');
    expect(a.disabled).toBe(true);
    expect(b.className).toBe('fs-settings-input fs-settings-input--text');
    expect(container.querySelector('select').className).toBe('fs-settings-select');
    expect(c.hasAttribute('class')).toBe(false);
    expect(c.hasAttribute('type')).toBe(false);
  });
});

// Checkbox / Radio / Switch.
describe.each([['Checkbox', Checkbox, 'checkbox'], ['Radio', Radio, 'radio']])('%s forwards props', (_name, Component, type) => {
  afterEach(cleanup);

  it('renders the native input with its type and passes everything else through', () => {
    const ref = createRef();
    const handlers = { onChange: vi.fn(), onClick: vi.fn(), onKeyDown: vi.fn(), onFocus: vi.fn() };
    const { container } = render(createElement(Component, {
      ref, ...handlers, checked: false,
      'data-testid': 't', 'aria-label': 'Label', title: 'Title', tabIndex: -1, id: 'c1', name: 'n', value: 'v',
      disabled: false, style: { accentColor: 'red' }, className: 'extra',
    }));
    const el = container.querySelector('input');
    expect(ref.current).toBe(el);
    expect(el.type).toBe(type);
    expect(el.checked).toBe(false);
    fireEvent.click(el); fireEvent.keyDown(el, { key: ' ' }); fireEvent.focus(el);
    for (const h of Object.values(handlers)) expect(h).toHaveBeenCalledTimes(1);
    expect(el.getAttribute('data-testid')).toBe('t');
    expect(el.getAttribute('aria-label')).toBe('Label');
    expect(el.getAttribute('title')).toBe('Title');
    expect(el.tabIndex).toBe(-1);
    expect(el.id).toBe('c1');
    expect(el.name).toBe('n');
    expect(el.value).toBe('v');
    expect(el.className).toBe('extra');
  });

  it('forwards disabled and has no class of its own', () => {
    const onChange = vi.fn();
    const { container } = render(createElement(Component, { onChange, disabled: true, checked: true }));
    const el = container.querySelector('input');
    expect(el.disabled).toBe(true);
    expect(el.checked).toBe(true);
    expect(el.hasAttribute('class')).toBe(false);
  });
});

describe('Switch', () => {
  afterEach(cleanup);

  it('keeps the ToggleSwitch markup and wiring', () => {
    const onChange = vi.fn();
    const { container } = render(createElement(Switch, { checked: 1, onChange, ariaLabel: 'Prevent sleep', id: 's1' }));
    const label = container.querySelector('label');
    const input = container.querySelector('input');
    expect(label.className).toBe('fs-switch-wrap');
    expect(label.getAttribute('for')).toBe('s1');
    expect(input.id).toBe('s1');
    expect(input.type).toBe('checkbox');
    expect(input.className).toBe('fs-switch-input');
    expect(input.checked).toBe(true);
    expect(input.getAttribute('aria-label')).toBe('Prevent sleep');
    expect(label.querySelector('span').className).toBe('fs-switch-slider');
    expect(label.children.length).toBe(2);
    fireEvent.click(input);
    expect(onChange).toHaveBeenCalledTimes(1);
  });
});

describe('Tab', () => {
  afterEach(cleanup);

  it('emits the existing class names and forwards everything else, with no role or keyboard handling of its own', () => {
    const ref = createRef();
    const onClick = vi.fn();
    const { container } = render(createElement('div', null,
      createElement(Tab, { ref, onClick, variant: 'settings-nav', active: true, 'data-testid': 't', role: 'radio', 'aria-checked': true, style: { gap: 'var(--fs-space-6)' } }, 'A'),
      createElement(Tab, { variant: 'settings-nav' }, 'B'),
      createElement(Tab, { variant: 'view-nav' }, 'C'),
      createElement(Tab, { variant: 'dock', className: 'extra', type: 'submit' }, 'D')));
    const [a, b, c, d] = container.querySelectorAll('button');
    expect(ref.current).toBe(a);
    expect(a.className).toBe('fs-settings-nav__item active');
    expect(a.type).toBe('button');
    expect(a.getAttribute('data-testid')).toBe('t');
    expect(a.getAttribute('role')).toBe('radio');
    expect(a.getAttribute('aria-checked')).toBe('true');
    expect(a.style.gap).toBe('var(--fs-space-6)');
    fireEvent.click(a);
    expect(onClick).toHaveBeenCalledTimes(1);
    expect(b.className).toBe('fs-settings-nav__item');
    expect(b.hasAttribute('role')).toBe(false);
    expect(b.hasAttribute('tabindex')).toBe(false);
    expect(c.hasAttribute('class')).toBe(false);
    expect(d.className).toBe('fs-chrome-btn extra');
    expect(d.type).toBe('submit');
  });
});

describe.each([['ModalOverlay', ModalOverlay], ['ModalPanel', ModalPanel]])('%s', (_name, Component) => {
  afterEach(cleanup);

  it('renders a plain <div>, forwards everything and adds no role, aria, tabIndex or key handling', () => {
    const ref = createRef();
    const handlers = { onClick: vi.fn(), onMouseDown: vi.fn(), onKeyDown: vi.fn() };
    const { container } = render(createElement(Component, {
      ref, ...handlers, role: 'dialog', 'aria-modal': 'true', 'aria-label': 'L', 'data-testid': 't', style: { padding: 'var(--fs-space-16)' },
    }, 'child'));
    const el = container.firstChild;
    expect(el.tagName).toBe('DIV');
    expect(ref.current).toBe(el);
    fireEvent.click(el); fireEvent.mouseDown(el); fireEvent.keyDown(el, { key: 'Escape' });
    for (const h of Object.values(handlers)) expect(h).toHaveBeenCalledTimes(1);
    expect(el.getAttribute('role')).toBe('dialog');
    expect(el.getAttribute('aria-modal')).toBe('true');
    expect(el.getAttribute('aria-label')).toBe('L');
    expect(el.getAttribute('data-testid')).toBe('t');
    expect(el.style.padding).toBe('var(--fs-space-16)');
    expect(el.textContent).toBe('child');
    const { container: bare } = render(createElement(Component, null));
    expect([...bare.firstChild.attributes].map((a) => a.name)).toEqual([]);
  });
});

describe('modal variants', () => {
  afterEach(cleanup);

  it('emit the existing class names', () => {
    const { container } = render(createElement('div', null,
      createElement(ModalOverlay, { variant: 'overlay' }),
      createElement(ModalOverlay, { variant: 'overlay', className: 'modal-backdrop' }),
      createElement(ModalPanel, { variant: 'card', size: 'lg' }),
      createElement(ModalPanel, { variant: 'card', className: 'fs-modal-panel' })));
    expect([...container.firstChild.children].map((c) => c.className)).toEqual([
      'fs-modal-overlay', 'fs-modal-overlay modal-backdrop', 'fs-modal-card fs-modal-card--lg', 'fs-modal-card fs-modal-panel']);
  });
});
