import { useCallback, useEffect, useImperativeHandle, useRef, useState } from "react";
import type { Ref } from "react";
import { api } from "../api";
import { prepareAttachmentFile } from "../image";
import { useT } from "../i18n";
import type { AttachmentDto } from "../types";
import { CloseIcon, PlusIcon } from "./Icons";
import { ImageLightbox } from "./ImageLightbox";

// The stored image cap the add tile enforces; the same number the backend
// rejects with, so the tile is inert exactly when the call would fail.
const MAX_IMAGES = 10;

// Maps a rejection — local prepare failure or backend error — to its catalog
// message: every string the view shows comes from the language catalog, and
// the known rules name their reason. The create card maps its refused save
// through it too, exactly as the merged form did.
export function mapAttachmentError(error: unknown, t: ReturnType<typeof useT>): string {
  const message = error instanceof Error ? error.message : String(error);
  if (/at most 10 images/.test(message)) return t("detail.attachment.cap");
  if (/larger than 1 MiB/.test(message)) return t("detail.attachment.tooLarge");
  if (/not a supported image|unsupported image format/.test(message)) {
    return t("detail.attachment.unsupported");
  }
  return t("detail.attachment.failed");
}

// The handle the cards reach into: the create card reads the pending batch
// when it saves, both cards consult the lightbox before letting Escape
// through, and the dialog's paste is forwarded here.
export interface AttachmentStripHandle {
  pendingUrls(): string[];
  previewOpen(): boolean;
  paste(e: React.ClipboardEvent): void;
}

interface AttachmentStripProps {
  // null is the create card: the pending list rides along with the creation;
  // a task id is the view card: every write goes through the api at once.
  taskId: number | null;
  // The card renders the error below its scroll view (today's slot), so the
  // strip reports instead of rendering.
  onError(message: string | null): void;
  ref?: Ref<AttachmentStripHandle>;
}

// The attachment strip, extracted from the detail form so both cards own the
// identical rules — picker, paste, removal, cap and errors — in one place.
// The image state is split by path: the stored set is the truth when a task
// id is given (writes go through immediately and the set re-reads), and the
// pending list is collected for the creation when it is not. The content map
// holds the fetched data URL of every stored image — listings carry metadata
// only.
export function AttachmentStrip({ taskId, onError, ref }: AttachmentStripProps) {
  const t = useT();
  const [stored, setStored] = useState<AttachmentDto[]>([]);
  const [contents, setContents] = useState<Record<number, string>>({});
  const [pending, setPending] = useState<{ key: number; url: string }[]>([]);
  const pendingKey = useRef(1);
  // The lightbox opens on a strip position; null keeps it closed. The
  // component mounts fresh on every open, so its internal state (position,
  // zoom, pan) starts over each time.
  const [previewIndex, setPreviewIndex] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);

  // (Re)reads the stored set and every image's content: the persisted state
  // is the truth, so an add or a removal simply re-reads it.
  const reload = useCallback(async () => {
    if (taskId === null) return;
    const list = await api.listTaskAttachments(taskId);
    setStored(list);
    const entries = await Promise.all(
      list.map(async (a) => [a.id, await api.getTaskAttachment(taskId, a.id)] as const),
    );
    setContents(Object.fromEntries(entries));
  }, [taskId]);

  useEffect(() => {
    void reload().catch((error: unknown) => {
      console.error("attachment load failed", error);
      onError(mapAttachmentError(error, t));
    });
  }, [reload, t, onError]);

  useImperativeHandle(ref, () => ({
    pendingUrls: () => pending.map((item) => item.url),
    previewOpen: () => previewIndex !== null,
    paste: handlePaste,
  }));

  const atCap = stored.length + pending.length >= MAX_IMAGES;

  // The lightbox reads the URLs already in memory: the strip's stored
  // contents in position order, then the pending items. A stored entry is
  // undefined only while reload's content fetches are in flight; the
  // lightbox shows its image area empty until the data URL arrives.
  const previewUrls: (string | undefined)[] = [
    ...stored.map((attachment) => contents[attachment.id]),
    ...pending.map((item) => item.url),
  ];

  // Adds prepared images: a local batch that would pass the cap is refused
  // here with the cap message, and every failure is reported below the strip.
  async function addPrepared(sources: string[]) {
    if (sources.length === 0) return;
    if (stored.length + pending.length + sources.length > MAX_IMAGES) {
      onError(t("detail.attachment.cap"));
      return;
    }
    onError(null);
    if (taskId === null) {
      setPending((prev) => [
        ...prev,
        ...sources.map((url) => ({ key: pendingKey.current++, url })),
      ]);
      return;
    }
    setBusy(true);
    try {
      await api.addTaskAttachments(taskId, sources);
      await reload();
    } catch (error) {
      onError(mapAttachmentError(error, t));
    } finally {
      setBusy(false);
    }
  }

  // The add tile: platform picker, prepared client-side, then through the
  // same path as a paste.
  async function handleAdd() {
    onError(null);
    try {
      const picked = await api.pickAttachmentImages();
      if (picked) await addPrepared(picked);
    } catch (error) {
      onError(mapAttachmentError(error, t));
    }
  }

  // A paste adds every image the clipboard holds and ignores everything
  // else, so text pasting in the fields is untouched.
  function handlePaste(e: React.ClipboardEvent) {
    const items = [...e.clipboardData.items].filter((item) =>
      item.type.startsWith("image/"),
    );
    if (items.length === 0) return;
    e.preventDefault();
    const files = items
      .map((item) => item.getAsFile())
      .filter((file): file is File => file !== null);
    if (files.length === 0) return;
    onError(null);
    void (async () => {
      setBusy(true);
      try {
        const sources: string[] = [];
        for (const file of files) sources.push(await prepareAttachmentFile(file));
        await addPrepared(sources);
      } catch (error) {
        onError(mapAttachmentError(error, t));
      } finally {
        setBusy(false);
      }
    })();
  }

  // Removal takes effect at once and without confirmation: the stored path
  // drops the row, the pending path drops the entry.
  async function removeImage(item: { kind: "stored"; attachment: AttachmentDto } | { kind: "pending"; key: number }) {
    onError(null);
    if (item.kind === "pending") {
      setPending((prev) => prev.filter((entry) => entry.key !== item.key));
      return;
    }
    if (taskId === null) return;
    setBusy(true);
    try {
      await api.deleteTaskAttachment(taskId, item.attachment.id);
      await reload();
    } catch (error) {
      onError(mapAttachmentError(error, t));
    } finally {
      setBusy(false);
    }
  }

  function removeTile(item: { kind: "stored"; attachment: AttachmentDto } | { kind: "pending"; key: number }, label: string) {
    return (
      <button
        type="button"
        onClick={() => void removeImage(item)}
        disabled={busy}
        aria-label={t("detail.attachment.remove")}
        title={label}
        className="absolute -top-1.5 -right-1.5 grid size-5 place-items-center rounded-full border border-line bg-raised text-danger shadow-sm hover:bg-sunken disabled:opacity-50"
      >
        <CloseIcon className="size-3" />
      </button>
    );
  }

  return (
    <>
      {/* The attachment strip: present in both cards, empty tasks included;
          the add tile closes the row and is inert at the cap. No horizontal
          padding: the tiles align flush with the card's other left edges. */}
      <div className="flex flex-wrap gap-2 py-2">
        {stored.map((attachment, index) => (
          <div key={attachment.id} className="relative">
            <button
              type="button"
              onClick={() => setPreviewIndex(index)}
              aria-label={t("detail.attachment.open")}
              className="detail-focus block size-18 overflow-hidden rounded-lg border border-line bg-raised"
            >
              {contents[attachment.id] !== undefined && (
                <img
                  src={contents[attachment.id]}
                  alt=""
                  className="size-full object-cover"
                />
              )}
            </button>
            {removeTile({ kind: "stored", attachment }, t("detail.attachment.remove"))}
          </div>
        ))}
        {pending.map((item, index) => (
          <div key={item.key} className="relative">
            <button
              type="button"
              onClick={() => setPreviewIndex(stored.length + index)}
              aria-label={t("detail.attachment.open")}
              className="detail-focus block size-18 overflow-hidden rounded-lg border border-line bg-raised"
            >
              <img src={item.url} alt="" className="size-full object-cover" />
            </button>
            {removeTile({ kind: "pending", key: item.key }, t("detail.attachment.remove"))}
          </div>
        ))}
        <button
          type="button"
          onClick={() => void handleAdd()}
          disabled={atCap || busy}
          aria-label={t("detail.attachment.add")}
          title={t("detail.attachment.add")}
          className="detail-focus grid size-18 place-items-center rounded-lg border border-dashed border-line text-muted hover:bg-raised disabled:cursor-not-allowed disabled:opacity-50"
        >
          <PlusIcon className="size-5" />
        </button>
      </div>

      {previewIndex !== null && (
        <ImageLightbox
          urls={previewUrls}
          index={previewIndex}
          closeLabel={t("detail.attachment.previewClose")}
          prevLabel={t("detail.attachment.previewPrev")}
          nextLabel={t("detail.attachment.previewNext")}
          onClose={() => setPreviewIndex(null)}
        />
      )}
    </>
  );
}
