// Project icon pipeline: the backend (or the browser file input) reads the
// source image, then the frontend downscales it once and stores the result as
// a small data URL. The database never sees the original multi-megabyte file.

const ICON_SIZE = 256;
const WEBP_QUALITY = 0.85;

function readFileAsDataUrl(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error ?? new Error("file read failed"));
    reader.readAsDataURL(file);
  });
}

// Center-crops to a square and exports a 256x256 WebP, so the stored chip image
// is small enough for the backend's 512 KiB validation cap.
export async function downscaleImage(source: string): Promise<string> {
  const blob = await (await fetch(source)).blob();
  const bitmap = await createImageBitmap(blob);
  try {
    const canvas = new OffscreenCanvas(ICON_SIZE, ICON_SIZE);
    const context = canvas.getContext("2d");
    if (!context) throw new Error("2D canvas is unavailable");
    const scale = Math.max(ICON_SIZE / bitmap.width, ICON_SIZE / bitmap.height);
    const width = bitmap.width * scale;
    const height = bitmap.height * scale;
    context.drawImage(
      bitmap,
      (ICON_SIZE - width) / 2,
      (ICON_SIZE - height) / 2,
      width,
      height,
    );
    const output = await canvas.convertToBlob({
      type: "image/webp",
      quality: WEBP_QUALITY,
    });
    return await readFileAsDataUrl(output);
  } finally {
    bitmap.close();
  }
}

// Browser-harness picker: a normal file input feeding the same downscale step.
export function pickImageFile(): Promise<string | null> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = "image/png,image/jpeg,image/webp,image/gif,image/bmp";
    // Kept in the document (invisibly) so the file picker has a real source
    // element and the harness can target it; removed when the choice settles.
    input.style.cssText =
      "position:fixed;inline-size:1px;block-size:1px;opacity:0;pointer-events:none;";
    const settle = (value: string | null) => {
      input.remove();
      resolve(value);
    };
    input.addEventListener(
      "change",
      () => {
        const file = input.files?.[0];
        if (!file) {
          settle(null);
          return;
        }
        readFileAsDataUrl(file).then(settle, () => settle(null));
      },
      { once: true },
    );
    input.addEventListener("cancel", () => settle(null), { once: true });
    document.body.append(input);
    input.click();
  });
}

// ---- the attachment pipeline ----
// The detail view's images: never the original file, always a re-encoded
// WebP within the storage limits. The ladder walks quality down first, then
// the edge, and rejects locally once the result still exceeds the cap — the
// browser never sends an oversized batch.

const ATTACHMENT_MAX_BYTES = 1024 * 1024;

// (long edge, quality) steps, in order: 1600 px at 0.8, then 0.6, then a
// smaller edge. The stored invariant is long edge <= 1600 and result <= 1 MiB.
const ATTACHMENT_LADDER: [number, number][] = [
  [1600, 0.8],
  [1600, 0.6],
  [1200, 0.6],
];

async function exportAttachment(
  source: string,
  maxEdge: number,
  quality: number,
): Promise<Blob> {
  const blob = await (await fetch(source)).blob();
  const bitmap = await createImageBitmap(blob);
  try {
    const scale = Math.min(1, maxEdge / Math.max(bitmap.width, bitmap.height));
    const width = Math.max(1, Math.round(bitmap.width * scale));
    const height = Math.max(1, Math.round(bitmap.height * scale));
    const canvas = new OffscreenCanvas(width, height);
    const context = canvas.getContext("2d");
    if (!context) throw new Error("2D canvas is unavailable");
    context.drawImage(bitmap, 0, 0, width, height);
    return await canvas.convertToBlob({ type: "image/webp", quality });
  } finally {
    bitmap.close();
  }
}

// Re-encodes one source data URL for attachment storage. Rejects with
// "attachment is larger than 1 MiB" once every ladder step still exceeds
// the cap, so the caller shows the named reason instead of sending it.
export async function prepareAttachment(source: string): Promise<string> {
  for (const [maxEdge, quality] of ATTACHMENT_LADDER) {
    const blob = await exportAttachment(source, maxEdge, quality);
    if (blob.size <= ATTACHMENT_MAX_BYTES) {
      return await readFileAsDataUrl(blob);
    }
  }
  throw new Error("attachment is larger than 1 MiB");
}

// Same ladder for a pasted file: read it, then prepare it.
export function prepareAttachmentFile(file: Blob): Promise<string> {
  return readFileAsDataUrl(file).then(prepareAttachment);
}

// Browser-harness picker for attachments: png/jpeg/webp only, several at a
// time, feeding the same prepare step. Cancelling settles with null.
export function pickAttachmentFiles(): Promise<string[] | null> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = "image/png,image/jpeg,image/webp";
    input.multiple = true;
    // Kept in the document (invisibly) so the file picker has a real source
    // element and the harness can target it; removed when the choice settles.
    input.style.cssText =
      "position:fixed;inline-size:1px;block-size:1px;opacity:0;pointer-events:none;";
    const settle = (value: string[] | null) => {
      input.remove();
      resolve(value);
    };
    input.addEventListener(
      "change",
      () => {
        const files = [...(input.files ?? [])];
        if (files.length === 0) {
          settle(null);
          return;
        }
        void Promise.all(files.map(readFileAsDataUrl)).then(settle, () => settle(null));
      },
      { once: true },
    );
    input.addEventListener("cancel", () => settle(null), { once: true });
    document.body.append(input);
    input.click();
  });
}
