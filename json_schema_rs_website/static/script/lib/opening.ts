/**
 * A box's Open files and Open folder buttons, and dropping files or a folder onto it: each hands
 * the documents read to the page.
 * @module
 */

import { type Doc, readDropped, readPicked } from "./files.ts";

/** Wire `box`'s open buttons, its hidden file inputs and dropping onto it to `open`. */
export function setUpOpening(box: HTMLElement, open: (opened: Doc[]) => void): void {
  const pickFiles: HTMLInputElement = box.querySelector("input.file:not(.file--folder)")!;
  const pickFolder: HTMLInputElement = box.querySelector("input.file--folder")!;
  box.querySelector("[data-open=file]")!.addEventListener("click", (): void => pickFiles.click());
  box.querySelector("[data-open=folder]")!.addEventListener("click", (): void => pickFolder.click());
  for (const [picker, folder] of [[pickFiles, false], [pickFolder, true]] as const) {
    picker.addEventListener("change", async (): Promise<void> => {
      if (picker.files) open(await readPicked(picker.files, folder));
      picker.value = "";
    });
  }

  // Dropping files or a folder onto the box opens them there.
  let depth: number = 0;
  const hasFiles = (event: DragEvent): boolean => event.dataTransfer?.types.includes("Files") ?? false;
  box.addEventListener("dragenter", (event: DragEvent): void => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    depth++;
    box.classList.add("is-dropping");
  });
  box.addEventListener("dragover", (event: DragEvent): void => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    event.dataTransfer!.dropEffect = "copy";
  });
  box.addEventListener("dragleave", (): void => {
    depth = Math.max(0, depth - 1);
    if (depth === 0) box.classList.remove("is-dropping");
  });
  box.addEventListener("drop", async (event: DragEvent): Promise<void> => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    depth = 0;
    box.classList.remove("is-dropping");
    open(await readDropped(event.dataTransfer!));
  });
}
