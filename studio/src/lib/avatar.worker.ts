import { createAvatarRenderer } from './superformulaAvatar';

const render = createAvatarRenderer();
self.onmessage = ({ data: seed }: MessageEvent<number>) => {
  void Promise.resolve()
    .then(() => render(seed))
    .then((blob) => self.postMessage(blob))
    .catch(() => self.postMessage(null));
};
