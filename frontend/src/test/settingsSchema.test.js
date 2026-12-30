import { describe, it, expect } from 'vitest';
import {
  ADVANCED_CATEGORIES,
  SETTINGS_FIELDS,
  PERFORMANCE_PRESETS,
} from '../pages/settings/settingsSchema.js';

describe('Settings Schema Invariants', () => {
  it('lists the Advanced pages in navigation order', () => {
    expect(ADVANCED_CATEGORIES.map((page) => page.id)).toEqual([
      'general', 'appearance', 'transfers', 'connection', 'tools', 'mcp',
    ]);
  });

  it('ensures every settings field maps to a valid category, has a groupBox, and proper metadata', () => {
    const validCategoryIds = new Set(ADVANCED_CATEGORIES.map((page) => page.id));

    expect(SETTINGS_FIELDS.length).toBeGreaterThan(30);

    for (const field of SETTINGS_FIELDS) {
      expect(field.key).toBeDefined();
      expect(typeof field.key).toBe('string');
      expect(['desktop', 'transfer', 'page']).toContain(field.store);
      expect(['boolean', 'number', 'select', 'text']).toContain(field.type);
      expect(field.label).toBeDefined();
      expect(field.groupBox).toBeDefined();
      expect(validCategoryIds.has(field.category)).toBe(true);

      if (field.type === 'select') {
        expect(Array.isArray(field.options)).toBe(true);
        expect(field.options.length).toBeGreaterThan(0);
      }
    }
  });

  it('defines realistic, transparent performance presets', () => {
    expect(PERFORMANCE_PRESETS.length).toBe(3);
    const presetIds = PERFORMANCE_PRESETS.map((p) => p.id);
    expect(presetIds).toEqual(['balanced', 'throughput', 'low']);

    const balanced = PERFORMANCE_PRESETS.find((p) => p.id === 'balanced');
    expect(balanced.transfers.maxParallelFiles).toBe(12);
    expect(balanced.transfers.sessionPoolSize).toBe(8);

    const throughput = PERFORMANCE_PRESETS.find((p) => p.id === 'throughput');
    expect(throughput.transfers.maxParallelFiles).toBe(32);
    expect(throughput.transfers.sessionPoolSize).toBe(16);

    const low = PERFORMANCE_PRESETS.find((p) => p.id === 'low');
    expect(low.transfers.maxParallelFiles).toBe(4);
    expect(low.desktop.lowResourceMode).toBe(true);
    expect(low.desktop.forceReducedMotion).toBe(true);
  });
});
