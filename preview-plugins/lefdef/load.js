// Feed the viewer through its existing browser file drop handler, on its own origin.
window.addEventListener('load', async () => {
  const read = () => fetch('/__inputs', { cache: 'no-store' }).then(r => r.json());
  const { files, watch } = await read();
  if (!files.length) return;
  const data = new DataTransfer();
  for (const [index, file] of files.entries()) {
    const response = await fetch('/__file/' + index);
    if (!response.ok) throw new Error(file.name);
    data.items.add(new File([await response.blob()], file.name));
  }
  window.dispatchEvent(new DragEvent('drop', { dataTransfer: data }));
  if (watch) setInterval(async () => {
    if (JSON.stringify((await read()).files) !== JSON.stringify(files)) location.reload();
  }, 2500);
});
