import { useCallback, useState, useSyncExternalStore, type ComponentPropsWithoutRef } from 'react';
import { getHarnessAvatar } from '../lib/harnessLogo';
import { avatarCache } from '../lib/avatarCache';
import { avatarSeed, getAvatarSvgDataUri } from '../lib/superformulaAvatarCore';

const visibility = new WeakMap<Element, (visible: boolean) => void>();
let observer: IntersectionObserver | undefined;

function observe(image: HTMLImageElement, notify: (visible: boolean) => void) {
  if (typeof IntersectionObserver === 'undefined') {
    notify(true);
    return;
  }
  observer ??= new IntersectionObserver((entries) => {
    for (const entry of entries) visibility.get(entry.target)?.(entry.isIntersecting);
  });
  visibility.set(image, notify);
  observer.observe(image);
  return () => {
    visibility.delete(image);
    observer?.unobserve(image);
  };
}

type AvatarImageProps = Omit<ComponentPropsWithoutRef<'img'>, 'src'> & {
  address: string;
  harness?: string;
  priority?: boolean;
};

export function AvatarImage({ address, harness, priority, ...props }: AvatarImageProps) {
  const avatar = getHarnessAvatar(harness, address);
  if (avatar) return <img {...props} src={avatar.src} data-agent-color={avatar.color} />;
  return <GeneratedAvatar {...props} seed={avatarSeed(address)} priority={priority} />;
}

function GeneratedAvatar({ seed, priority, ...props }: Omit<AvatarImageProps, 'address'> & { seed: number }) {
  const [visible, setVisible] = useState(false);
  const ref = useCallback((image: HTMLImageElement | null) => {
    if (image) return observe(image, setVisible);
  }, []);
  const subscribe = useCallback((notify: () => void) => (
    visible ? avatarCache.subscribe(seed, notify, priority) : () => {}
  ), [visible, seed, priority]);
  // Use a warm URL on the very first paint, before the observer reports visibility.
  const url = useSyncExternalStore(subscribe, () => avatarCache.get(seed), () => undefined);
  return <img {...props} ref={ref} decoding="async" src={url ?? getAvatarSvgDataUri(seed)} />;
}
