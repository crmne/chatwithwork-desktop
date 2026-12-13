// Where the device key lives: the extension's own IndexedDB, as a CryptoKey
// the browser keeps without ever handing its private half to a script. A new
// pairing makes a new key; signing out deletes it.

import { generatePair, keyFromPair, type DeviceKey } from "./dpop.js";

const DATABASE = "chatwithwork";
const STORE = "keys";
const ID = "device";

function open(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(DATABASE, 1);
    request.onupgradeneeded = () => request.result.createObjectStore(STORE);
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function transact<T>(mode: IDBTransactionMode, work: (store: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  const db = await open();
  try {
    // A request's success isn't the write: the transaction can still abort
    // as it commits (a full or failing disk), so the answer waits for it.
    return await new Promise<T>((resolve, reject) => {
      const transaction = db.transaction(STORE, mode);
      const request = work(transaction.objectStore(STORE));
      transaction.oncomplete = () => resolve(request.result);
      transaction.onabort = () => reject(transaction.error ?? request.error ?? new Error("the key store's transaction aborted"));
      transaction.onerror = () => reject(transaction.error ?? request.error);
    });
  } finally {
    db.close();
  }
}

export async function storedKey(): Promise<DeviceKey | null> {
  const pair = await transact<CryptoKeyPair | undefined>("readonly", (store) => store.get(ID));
  return pair ? keyFromPair(pair) : null;
}

// A fresh key for a new pairing, replacing any before it.
export async function newKey(): Promise<DeviceKey> {
  const pair = await generatePair();
  await transact("readwrite", (store) => store.put(pair, ID));
  return keyFromPair(pair);
}

export async function forgetKey(): Promise<void> {
  await transact("readwrite", (store) => store.delete(ID));
}
