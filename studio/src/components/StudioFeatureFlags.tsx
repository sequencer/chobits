import type { JSX, ReactNode } from 'react';
import { FeatureFlags } from '@carbon/react';

/**
 * Enables Carbon v12 opt-in feature flags across Studio components so early-migration
 * components adopt v12 behavior without flipping unrelated v12 breaking changes globally.
 */
export function StudioFeatureFlags({ children }: { children: ReactNode }): JSX.Element {
  return (
    <FeatureFlags
      enableFocusWrapWithoutSentinels
      enableV12Autoalign
      enableV12DynamicFloatingStyles
      enableV12TileRadioIcons
      enableV12TileDefaultIcons
      enableV12Overflowmenu
    >
      {children}
    </FeatureFlags>
  );
}
