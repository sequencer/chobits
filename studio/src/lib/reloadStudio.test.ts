import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { afterEach, expect, it, vi } from 'vitest';
import { reloadStudio } from './reloadStudio';

const route = 'https://studio.example/projects/one?view=thread#post-44';
const html = readFileSync('index.html', 'utf8');
const startup = html.match(/<script>([\s\S]*?)<\/script>/)![1]!;

afterEach(() => vi.unstubAllGlobals());

function openDocument(href: string) {
  const location = { href, replace: vi.fn() };
  const history = { state: { page: 1 }, replaceState: vi.fn() };
  const window = new EventTarget();
  class HTMLScriptElement extends EventTarget {
    type = 'module';
  }
  runInNewContext(startup, { window, location, history, HTMLScriptElement, URL });
  function failEntry() {
    const event = new Event('error');
    Object.defineProperty(event, 'target', { value: new HTMLScriptElement() });
    window.dispatchEvent(event);
  }
  return { window, location, history, failEntry };
}

it('refreshes the current route and removes the cache buster before routing', () => {
  const location = { href: route, replace: vi.fn() };
  vi.stubGlobal('window', { location });
  reloadStudio();
  const href = location.replace.mock.calls[0]![0];
  expect(new URL(href).searchParams.has('_studioReload')).toBe(true);
  const { history } = openDocument(href);
  expect(history.replaceState).toHaveBeenCalledWith(history.state, '', route);
});

it('retries a missing entry module only once', () => {
  const first = openDocument(route);
  first.failEntry();
  expect(first.location.replace).toHaveBeenCalledOnce();
  const retry = openDocument(first.location.replace.mock.calls[0]![0]);
  retry.failEntry();
  expect(retry.location.replace).not.toHaveBeenCalled();
});
