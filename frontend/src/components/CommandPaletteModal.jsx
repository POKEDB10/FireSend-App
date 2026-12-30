import { isSftp } from '../utils/serverType.js';
import { useState, useEffect, useMemo, useRef } from 'react';
import { Button, IconButton } from './ui/Button.jsx';
import AppIcon from './AppIcon.jsx';
import { Input } from './ui/Input.jsx';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';

export default function CommandPaletteModal({
  sftp = true,
  isOpen,
  onClose,
  profiles = [],
  onConnectProfile,
  onOpenRemoteUrlUpload,
  onOpenSettings,
  onOpenTerminal,
  onOpenSync,
  onClearTransfers,
  onNavigateRemote,
}) {
  const [query, setQuery] = useState('');
  const [selectedIndex, setSelectedIndex] = useState(0);
  const inputRef = useRef(null);
  const selectedRef = useRef(null);

  useEffect(() => {
    if (isOpen) {
      setQuery('');
      setSelectedIndex(0);
      setTimeout(() => inputRef.current?.focus(), 50);
    }
  }, [isOpen]);

  const commands = useMemo(() => {
    const list = [
      // Core Actions
      {
        id: 'action_remote_url',
        category: 'Transfers',
        title: 'Upload from a URL',
        subtitle: 'From an HTTP or HTTPS address to the server',
        action: () => {
          onClose();
          onOpenRemoteUrlUpload?.();
        },
      },
      {
        id: 'action_terminal',
        category: 'Tools',
        title: 'Open terminal',
        subtitle: 'Type commands on the server',
        action: () => {
          onClose();
          onOpenTerminal?.();
        },
      },
      {
        id: 'action_sync',
        category: 'Tools',
        title: 'Compare and sync folders',
        subtitle: 'See the differences first, then choose what to copy',
        action: () => {
          onClose();
          onOpenSync?.();
        },
      },
      {
        id: 'action_clear_transfers',
        category: 'Transfers',
        title: 'Clear completed transfers',
        subtitle: 'Take finished transfers off the list',
        action: () => {
          onClose();
          onClearTransfers?.();
        },
      },
      {
        id: 'action_settings',
        category: 'System',
        title: 'Open FireSend settings',
        subtitle: 'Speed limits, transfers, appearance, security',
        action: () => {
          onClose();
          onOpenSettings?.();
        },
      },
      {
        id: 'action_tour',
        category: 'Help',
        title: 'Show the tour',
        subtitle: 'A one-minute walk through the window',
        action: () => {
          onClose();
          window.dispatchEvent(new CustomEvent('firesend:tour'));
        },
      },
    ];

    // Profiles
    profiles.forEach((p) => {
      list.push({
        id: `profile_${p.id}`,
        category: isSftp(p.protocol) ? 'SSH profiles' : 'Profiles',
        title: `Connect: ${p.name || p.host}`,
        subtitle: `${p.username}@${p.host}:${p.port || 22}`,
        action: () => {
          onClose();
          onConnectProfile?.(p);
        },
      });
    });

    // Common Remote Shortcuts
    ['/var/log', '/etc', '/home', '/tmp', '/opt', '/var/www'].forEach((path) => {
      list.push({
        id: `path_remote_${path}`,
        category: 'Server folders',
        title: `Go to remote: ${path}`,
        subtitle: 'Open this folder on the server',
        action: () => {
          onClose();
          onNavigateRemote?.(path);
        },
      });
    });

    return sftp ? list : list.filter(cmd => cmd.id !== 'action_terminal');
  }, [
    sftp,
    profiles,
    onClose,
    onOpenRemoteUrlUpload,
    onOpenTerminal,
    onOpenSync,
    onClearTransfers,
    onOpenSettings,
    onConnectProfile,
    onNavigateRemote,
  ]);

  const filteredCommands = useMemo(() => {
    if (!query.trim()) return commands.slice(0, 30);
    const q = query.toLowerCase();
    return commands.filter(
      (c) =>
        c.title.toLowerCase().includes(q) ||
        c.subtitle.toLowerCase().includes(q) ||
        c.category.toLowerCase().includes(q)
    );
  }, [commands, query]);

  useEffect(() => {
    setSelectedIndex(0);
  }, [query]);

  useEffect(() => {
    if (isOpen) selectedRef.current?.scrollIntoView?.({ block: 'nearest' });
  }, [isOpen, selectedIndex]);

  const handleKeyDown = (e) => {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setSelectedIndex((idx) => (idx + 1) % Math.max(1, filteredCommands.length));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setSelectedIndex((idx) => (idx - 1 + filteredCommands.length) % Math.max(1, filteredCommands.length));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (filteredCommands[selectedIndex]) {
        filteredCommands[selectedIndex].action();
      }
    } else if (e.key === 'Escape') {
      e.preventDefault();
      onClose();
    }
  };

  const panelRef = useRef(null);
  useModalFocus(panelRef, { open: isOpen, onEscape: onClose });

  if (!isOpen) return null;

  return (
    <ModalOverlay variant="overlay" onClick={onClose}>
      <ModalPanel variant="card" className="fs-command-palette"
        ref={panelRef} role="dialog" aria-modal="true" aria-label="Command palette"
        onClick={(e) => e.stopPropagation()}>
        <div className="fs-modal-header">
          <h3>Commands</h3>
          <IconButton variant="icon" onClick={onClose} aria-label="Close" title="Close"><AppIcon name="close" size={14} /></IconButton>
        </div>
        <div className="fs-command-search">
          <Input variant="input" ref={inputRef} type="text" autoFocus aria-label="Search commands"
            placeholder="Search commands, server folders or profiles"
            value={query} onChange={(e) => setQuery(e.target.value)} onKeyDown={handleKeyDown} />
        </div>
        <div className="fs-modal-body">
          {!filteredCommands.length && <div className="fs-dim">No matching commands. Try another search.</div>}
          {filteredCommands.map((cmd, idx) => (
            <Button key={cmd.id} className="fs-command-row" title={cmd.subtitle}
              ref={idx === selectedIndex ? selectedRef : undefined}
              onClick={cmd.action} aria-current={idx === selectedIndex}
              onMouseMove={() => setSelectedIndex(idx)}>
              <span>{cmd.category}</span>
              <span title={cmd.title}>{cmd.title}</span>
              {idx === selectedIndex && <kbd>Enter</kbd>}
            </Button>
          ))}
        </div>
        <div className="fs-modal-footer">
          <span className="fs-form-hint">Up and Down to select, Esc to close</span>
          <Button variant="chrome" active disabled={!filteredCommands.length}
            onClick={() => filteredCommands[selectedIndex]?.action()}>Run command</Button>
        </div>
      </ModalPanel>
    </ModalOverlay>
  );
}
