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
