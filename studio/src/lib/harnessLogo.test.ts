import { expect, it } from 'vitest';
import { getHarnessAvatar } from './harnessLogo';

it('keeps agent colors when a UUID is renamed or referenced with another address form', () => {
  const uuid = '4c4ef962-47dd-4683-8d05-52b4e8a6944d';
  const avatar = getHarnessAvatar('codex', `agent@site~${uuid}`);
  expect(avatar?.color).toBeTruthy();
  expect(getHarnessAvatar(' Codex ', `@renamed~${uuid}@site`)).toEqual(avatar);
  expect(getHarnessAvatar('custom', 'agent@site')).toBeUndefined();
});

it('uses both foregrounds and all sixteen colors for each bundled harness', () => {
  for (const id of ['codex', 'claude', 'omp', 'opencode', 'agy']) {
    const colors = new Set<string>();
    for (let i = 0; i < 256; i++) {
      const avatar = getHarnessAvatar(id, `agent-${i}@site`);
      if (!avatar?.color) throw new Error(`Missing avatar for ${id}`);
      colors.add(avatar.color);
      expect(avatar.src.endsWith('#light')).toBe(avatar.color.endsWith('-70'));
    }
    expect(colors.size).toBe(16);
  }
});
