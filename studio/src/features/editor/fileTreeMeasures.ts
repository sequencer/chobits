import type { CSSProperties } from 'react';

const ROW_HEIGHT = 24;
const TOUCH_ROW_HEIGHT = 34;
const BASE_FONT_SIZE = 13;
const ICON_SIZE = 16;
const INDENT = 14;

/** Computes scaled CSS custom properties for VS Code-style file tree rows & indent guides. */
export function treeMeasures(fontSize: number, coarse = false) {
  const scaled = (pixels: number) => Math.round((pixels * fontSize) / BASE_FONT_SIZE);
  const rowHeight = Math.max(coarse ? TOUCH_ROW_HEIGHT : 0, scaled(ROW_HEIGHT));
  return {
    rowHeight,
    style: {
      '--row-height': `${rowHeight}px`,
      '--icon': `${scaled(ICON_SIZE)}px`,
      '--indent': `${scaled(INDENT)}px`,
      fontSize: `${fontSize}px`,
    } as CSSProperties,
  };
}
