// Use the viewer's file import path so its worker parses the actual LEF and DEF.
window.addEventListener('load', async () => {
  const selection = new URLSearchParams(location.search);
  const files = new DataTransfer();
  for (const name of ['inverter.lef', 'chain.def']) {
    if (selection.get(name) === '0') continue;
    const response = await fetch('./' + name);
    if (!response.ok) throw new Error('Cannot open ' + name);
    files.items.add(new File([await response.blob()], name));
  }
  if (files.files.length) window.dispatchEvent(new DragEvent('drop', { dataTransfer: files }));
});
