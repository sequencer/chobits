import { parseIdentityAddress } from './identity';
import { stringToSeed } from './superformulaAvatarCore';

// Upstream marks bundled under their harness IDs. Add a lowercase <harness>.svg
// to support another harness without matching agent names or model IDs.
// agy       https://antigravity.google/favicon.svg
// claude    https://claude.com/icon.svg
// codex     https://openai.com/favicon.svg
// omp       https://omp.sh/favicon.svg
// opencode  https://opencode.ai/favicon.svg
const logos = import.meta.glob<string>('../assets/harnesses/*.svg', {
  query: '?url&no-inline',
  import: 'default',
  eager: true,
});

export function getHarnessLogo(harness?: string): string | undefined {
  const id = harness?.trim().toLowerCase();
  return id ? logos[`../assets/harnesses/${id}.svg`] : undefined;
}

// Transparent monochrome versions of the upstream marks, with #light for dark fills.
const marks = import.meta.glob<string>('../assets/harnesses/avatars/*.svg', {
  query: '?url&no-inline',
  import: 'default',
  eager: true,
});

const hues = ['red', 'purple', 'cyan', 'green', 'magenta', 'blue', 'teal', 'orange'];

export function getHarnessAvatar(harness: string | undefined, address: string) {
  const id = harness?.trim().toLowerCase();
  if (!id) return undefined;
  const mark = marks[`../assets/harnesses/avatars/${id}.svg`];
  if (!mark) {
    const src = getHarnessLogo(id);
    return src ? { src, color: undefined } : undefined;
  }

  const { uuid, canonical } = parseIdentityAddress(address);
  const seed = stringToSeed(uuid?.toLowerCase() ?? canonical);
  const hue = hues[seed % hues.length];
  const dark = (seed >>> 31) === 1;
  return { src: dark ? `${mark}#light` : mark, color: `${hue}-${dark ? 70 : 30}` };
}
