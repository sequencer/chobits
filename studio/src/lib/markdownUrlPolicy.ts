const SAFE_EXTERNAL_LINK_RE = /^(?:https?:\/\/|mailto:|chobits-thread:\/\/|#)/i;

export const isSafeExternalLinkUrl = (url: string): boolean => SAFE_EXTERNAL_LINK_RE.test(url.trim());

export function isAllowedRenderedImageSrc(src: string): { allowed: boolean; isExternal: boolean } {
  return src.startsWith('https://') ? { allowed: true, isExternal: true } : { allowed: false, isExternal: false };
}

export function isAllowedRenderedLinkHref(href: string): boolean {
  return isSafeExternalLinkUrl(href);
}
