// A new document URL bypasses cached HTML. Vite fingerprints the assets it references.
export function reloadStudio() {
  const url = new URL(window.location.href);
  url.searchParams.set('_studioReload', String(Date.now()));
  window.location.replace(url.href);
}
