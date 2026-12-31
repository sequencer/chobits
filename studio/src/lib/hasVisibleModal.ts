function isVisible(dialog: Element): boolean {
  if (dialog.closest('[aria-hidden="true"], [hidden]')) return false;
  // Carbon keeps closed dialogs mounted with visibility: hidden.
  if (dialog.checkVisibility) return dialog.checkVisibility({ visibilityProperty: true });

  // Older browsers lack checkVisibility. Unlike visibility, display is not inherited.
  if (getComputedStyle(dialog).visibility === 'hidden') return false;
  for (let node: Element | null = dialog; node; node = node.parentElement) {
    if (getComputedStyle(node).display === 'none') return false;
  }
  return true;
}

export function hasVisibleModal(): boolean {
  return Array.from(document.querySelectorAll('dialog[open], [aria-modal="true"]')).some(isVisible);
}
