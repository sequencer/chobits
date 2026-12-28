import { expect, it } from 'vitest';
import { phrasePrompt } from './phraseCompletion';

it('only shares a bounded prose tail and skips mentions, leases, code and commands', () => {
  for (const input of ['@alice please check', '/secret hello', '🔒$TOKEN please check', '~~~rust\nplease check',
    'read `file` first', 'see https://example.com please', '> quoted text', 'sk-abcdef hello', 'hi']) {
    expect(phrasePrompt(input, input.length)).toBeNull();
  }
  const input = 'unrelated\n' + '数'.repeat(600);
  expect(phrasePrompt(input, input.length)).toBe('数'.repeat(512));
  expect(phrasePrompt(input, input.length - 1)).toBeNull();
});
