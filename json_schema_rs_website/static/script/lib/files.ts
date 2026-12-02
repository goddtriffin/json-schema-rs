/**
 * Reading files the visitor opens or drops into documents: one file, several, or a folder
 * (walked with an explicit queue, never recursion, so a deep tree cannot overflow the stack).
 * @module
 */

/** A document the playground holds, as the core reads it. */
export interface Doc {
  name: string;
  text: string;
}

/** True for a file a folder walk keeps: JSON documents only, so a folder's README is skipped. */
function isJson(name: string): boolean {
  return name.toLowerCase().endsWith(".json");
}

/** Sorted by name, so a folder opens in the same order on every browser. */
function sorted(docs: Doc[]): Doc[] {
  return docs.sort((a: Doc, b: Doc): number => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
}

/** The files a picker returned. A folder pick keeps its JSON files, named by their path. */
export async function readPicked(files: FileList, folder: boolean): Promise<Doc[]> {
  const picked: File[] = [...files].filter((file: File): boolean => !folder || isJson(file.name));
  const docs: Doc[] = await Promise.all(
    picked.map(async (file: File): Promise<Doc> => ({
      name: (folder && file.webkitRelativePath) || file.name,
      text: await file.text(),
    })),
  );
  return sorted(docs);
}

function fileOf(entry: FileSystemFileEntry): Promise<File> {
  return new Promise((resolve, reject): void => entry.file(resolve, reject));
}

/** Every entry in `directory`: `readEntries` answers in batches until it returns none. */
async function entriesOf(directory: FileSystemDirectoryEntry): Promise<FileSystemEntry[]> {
  const reader: FileSystemDirectoryReader = directory.createReader();
  const all: FileSystemEntry[] = [];
  for (;;) {
    const batch: FileSystemEntry[] = await new Promise((resolve, reject): void => reader.readEntries(resolve, reject));
    if (batch.length === 0) return all;
    all.push(...batch);
  }
}

/**
 * What was dropped: files as they are, and every JSON file inside a dropped folder, named by
 * its path below the drop.
 */
export async function readDropped(transfer: DataTransfer): Promise<Doc[]> {
  const queue: FileSystemEntry[] = [];
  const loose: File[] = [];
  for (const item of [...transfer.items]) {
    if (item.kind !== "file") continue;
    const entry: FileSystemEntry | null = item.webkitGetAsEntry?.() ?? null;
    if (entry) queue.push(entry);
    else {
      const file: File | null = item.getAsFile();
      if (file) loose.push(file);
    }
  }
  const docs: Doc[] = await Promise.all(
    loose.map(async (file: File): Promise<Doc> => ({ name: file.name, text: await file.text() })),
  );
  const top: Set<FileSystemEntry> = new Set(queue);
  while (queue.length > 0) {
    const entry: FileSystemEntry = queue.shift()!;
    if (entry.isDirectory) {
      queue.push(...await entriesOf(entry as FileSystemDirectoryEntry));
    } else if (top.has(entry) || isJson(entry.name)) {
      const file: File = await fileOf(entry as FileSystemFileEntry);
      docs.push({ name: entry.fullPath.replace(/^\//, ""), text: await file.text() });
    }
  }
  return sorted(docs);
}
