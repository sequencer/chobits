import type { PreviewInputs, PreviewPlugin } from '../api/httpClient';

export const layoutFiles = ['layout/inverter.lef', 'layout/chain.def'];
export const plate = 'models/plate.py';
const root = import.meta.env.BASE_URL + 'previews/';

export interface DemoPreview {
  id: string;
  plugin: string;
  name: string;
  user: string;
  threadId: string;
  files?: string[];
}

// The build copies the same manifests the site operator installs. Fill in
// omitted fields just as the Rust API would, then preselect the bundled inputs.
export async function loadPreviewPlugins(): Promise<PreviewPlugin[]> {
  const response = await fetch(root + 'catalog.json');
  if (!response.ok) throw new Error('Cannot load the preview catalog');
  const manifests: PreviewPlugin[] = await response.json();
  return manifests.map(({ id, name, version, description, minimumWidth, inputs }) => ({
    id, name, version, description, minimumWidth,
    inputs: inputs.map((field) => ({
      ...field,
      optional: field.optional ?? false,
      extensions: field.extensions ?? [],
      default: field.id === 'model' ? plate : field.id === 'files' ? layoutFiles
        : field.id === 'watch' ? false : field.default ?? null,
    })),
  }));
}

export function selectedFiles(inputs: PreviewInputs): string[] {
  const files = inputs.files;
  return Array.isArray(files) ? layoutFiles.filter((file) => files.includes(file)) : layoutFiles;
}

// Never turn a supplied command, file path or plugin ID into a navigation target.
export function staticPreviewUrl(item?: Pick<DemoPreview, 'plugin' | 'files'>): string {
  switch (item?.plugin) {
    case 'web': return root + 'web/index.html';
    case 'offshape': return root + 'offshape/index.html';
    case 'lefdef': {
      const query = new URLSearchParams();
      for (const path of layoutFiles) {
        if (item.files && !item.files.includes(path)) query.set(path.slice('layout/'.length), '0');
      }
      return root + 'lefdef/index.html' + (query.size ? '?' + query : '');
    }
    default: return 'about:blank';
  }
}
