import { describe, expect, it } from 'vitest';
import { COMMON_MESSAGES, interpolate, type SliceCatalog } from './common';
import { CRONJOB_MESSAGES } from './cronjobMessages';
import { IDENTITY_MESSAGES } from './identityMessages';
import { MARKDOWN_MESSAGES } from './markdownMessages';
import { PANEL_MESSAGES } from './panelMessages';
import { SHELL_MESSAGES } from './shellMessages';
import { THREAD_MESSAGES } from './threadMessages';

function extractPlaceholders(text: string): string[] {
  const matches = text.match(/\{(\w+)\}/g) ?? [];
  return [...new Set(matches)].sort();
}

function assertCatalogParity(name: string, catalog: SliceCatalog<string>): void {
  const zhKeys = Object.keys(catalog['zh-CN']).sort();
  const enKeys = Object.keys(catalog.en).sort();
  expect(zhKeys, `${name}: key mismatch between zh-CN and en`).toEqual(enKeys);

  for (const key of zhKeys) {
    const zhVal = catalog['zh-CN'][key];
    const enVal = catalog.en[key];
    expect(typeof zhVal, `${name}.${key} zh-CN type`).toBe('string');
    expect(typeof enVal, `${name}.${key} en type`).toBe('string');
    expect(
      (zhVal!.trim().length > 0) || (enVal!.trim().length > 0),
      `${name}.${key} both zh-CN and en are empty`,
    ).toBe(true);
    expect(
      extractPlaceholders(zhVal!),
      `${name}.${key} placeholder mismatch`,
    ).toEqual(extractPlaceholders(enVal!));
  }
}

describe('studio i18n catalogs', () => {
  it('maintains identical keys, non-empty strings, and matching placeholders between zh-CN and en', () => {
    assertCatalogParity('COMMON_MESSAGES', COMMON_MESSAGES);
    assertCatalogParity('SHELL_MESSAGES', SHELL_MESSAGES);
    assertCatalogParity('THREAD_MESSAGES', THREAD_MESSAGES);
    assertCatalogParity('PANEL_MESSAGES', PANEL_MESSAGES);
    assertCatalogParity('CRONJOB_MESSAGES', CRONJOB_MESSAGES);
    assertCatalogParity('IDENTITY_MESSAGES', IDENTITY_MESSAGES);
    assertCatalogParity('MARKDOWN_MESSAGES', MARKDOWN_MESSAGES);
  });

  it('interpolates template placeholders cleanly', () => {
    expect(interpolate(COMMON_MESSAGES['zh-CN'].threadPrefix, { iid: 42 })).toBe('话题 #42');
    expect(interpolate(COMMON_MESSAGES.en.threadPrefix, { iid: 42 })).toBe('Thread #42');
    expect(interpolate('未替换 {missing}', { other: 1 })).toBe('未替换 {missing}');
  });
});
