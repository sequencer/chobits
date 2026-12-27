// Bump when the formula, camera, materials or output settings change.
const VERSION = 1;
const STORE = 'images';
let database: Promise<IDBDatabase | null> | undefined;

function openDatabase(): Promise<IDBDatabase | null> {
  return database ??= new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open('chobits-avatars', VERSION);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (db.objectStoreNames.contains(STORE)) db.deleteObjectStore(STORE);
      db.createObjectStore(STORE);
    };
    request.onsuccess = () => {
      const db = request.result;
      db.onversionchange = () => {
        db.close();
        database = undefined;
      };
      resolve(db);
    };
    request.onerror = () => reject(request.error);
    request.onblocked = () => reject(new Error('Avatar cache upgrade blocked'));
  }).catch(() => null);
}

// Transaction completion (not request success) makes the write visible to the next tab.
async function access(seed: number, image?: Blob): Promise<Blob | null> {
  const db = await openDatabase();
  if (!db) return null;
  return new Promise<Blob | null>((resolve, reject) => {
    const tx = db.transaction(STORE, image ? 'readwrite' : 'readonly');
    const store = tx.objectStore(STORE);
    const request = image ? store.put(image, seed) : store.get(seed);
    tx.oncomplete = () => {
      const blob = request.result;
      resolve(blob instanceof Blob && blob.size && /^image\/(webp|png)$/.test(blob.type) ? blob : null);
    };
    tx.onabort = () => reject(tx.error);
  }).catch(() => null);
}

export const avatarStorage = {
  read: (seed: number) => access(seed),
  async renderOnce(seed: number, render: () => Promise<Blob | null>): Promise<Blob | null> {
    const generate = async () => {
      const image = await render();
      if (image) await access(seed, image);
      return image;
    };
    if (!(await openDatabase())) return generate();
    let acquired = false;
    try {
      const locks = globalThis.navigator?.locks;
      if (!locks) return generate();
      return await locks.request(`chobits-avatar:v${VERSION}:${seed}`, async () => {
        acquired = true;
        // Another tab may have filled the cache while this seed was queued.
        return (await access(seed)) ?? generate();
      });
    } catch (error) {
      // A denied lock should only disable cross-tab coordination.
      if (acquired) throw error;
      return generate();
    }
  },
};
