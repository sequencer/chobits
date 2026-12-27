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
