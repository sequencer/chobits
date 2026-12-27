// @vitest-environment happy-dom
import { act, StrictMode, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { useGhostWordCompletion } from './useGhostWordCompletion';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it('requests predictions only after commit and ignores stale viewer results', async () => {
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  let resolveFirst!: (value: string) => void;
  let resolveSecond!: (value: string) => void;
  const first = new Promise<string>((resolve) => { resolveFirst = resolve; });
  const second = new Promise<string>((resolve) => { resolveSecond = resolve; });
  const fetcher = vi.fn(() => {
    const committed = container.querySelector('output')?.dataset.viewer;
    return committed === 'alice' ? first : second;
  });
  function Probe({ viewer }: { viewer: string }) {
    const binding = useGhostWordCompletion({
      text: 'hel', viewerScope: viewer, textareaRef: useRef(null), customFetcher: fetcher, onApplyText: () => {},
    });
    return (
      <>
        <button onClick={binding.handleFocus}>Focus</button>
        <output data-viewer={viewer}>{binding.ghostSuffix}</output>
      </>
    );
  }
  const render = async (viewer: string) => {
    await act(async () => root.render(<StrictMode><Probe viewer={viewer} /></StrictMode>));
  };
  try {
    await render('alice');
    expect(fetcher).not.toHaveBeenCalled();
    await act(async () => container.querySelector('button')!.click());
    expect(fetcher).toHaveBeenCalledTimes(1);
    await render('bob');
    expect(fetcher).toHaveBeenCalledTimes(2);
    await act(async () => resolveFirst('p'));
    expect(container.querySelector('output')?.textContent).toBe('');
    await act(async () => resolveSecond('lo'));
    expect(container.querySelector('output')?.textContent).toBe('lo');
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
