import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api";
import { prepareAttachmentFile } from "../image";
import { useT } from "../i18n";
import type { AttachmentDto, TaskDto } from "../types";
import { CloseIcon, PlusIcon, TrashIcon } from "./Icons";

// App state driving the overlay: edit an existing task, or create a new one
// in the column the "+" or the board context menu named. There is no close
// control; Escape and a backdrop click dismiss through the dialog, and a
// successful save closes it (App).
export type DetailState =
  | { mode: "edit"; task: TaskDto }
  | { mode: "create"; targetStatus: string };

interface TaskDetailProps {
  detail: DetailState;
  onClose(): void;
  // Resolves with null on success; otherwise the rejection's message, which
  // the view renders below the strip. The view stays open either way when
  // the save is refused (App closes it on success).
  onSave(title: string, description: string, images: string[]): Promise<string | null>;
  onDelete(): void;
}

// The stored image cap the add tile enforces; the same number the backend
// rejects with, so the tile is inert exactly when the call would fail.
const MAX_IMAGES = 10;

// Maps a rejection — local prepare failure or backend error — to its catalog
// message: every string the view shows comes from the language catalog, and
// the known rules name their reason.
function mapAttachmentError(error: unknown, t: ReturnType<typeof useT>): string {
  const message = error instanceof Error ? error.message : String(error);
  if (/at most 10 images/.test(message)) return t("detail.attachment.cap");
  if (/larger than 1 MiB/.test(message)) return t("detail.attachment.tooLarge");
  if (/not a supported image|unsupported image format/.test(message)) {
    return t("detail.attachment.unsupported");
  }
  return t("detail.attachment.failed");
}

// Detail is an overlay: closing it always returns to the view it was opened from.
export function TaskDetail({ detail, onClose, onSave, onDelete }: TaskDetailProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const confirmRef = useRef<HTMLDialogElement>(null);
  const descRef = useRef<HTMLTextAreaElement>(null);
  const editing = detail.mode === "edit";
  const taskId = editing ? detail.task.id : null;
  const [title, setTitle] = useState(editing ? detail.task.title : "");
  const [description, setDescription] = useState(
    editing ? (detail.task.description ?? "") : "",
  );

  // The image state, split by mode: the stored set is the truth in edit mode
  // (writes go through immediately), and the pending list rides along with
  // the creation in create mode. The content map holds the fetched data URL
  // of every stored image — listings carry metadata only.
  const [stored, setStored] = useState<AttachmentDto[]>([]);
  const [contents, setContents] = useState<Record<number, string>>({});
  const [pending, setPending] = useState<{ key: number; url: string }[]>([]);
  const pendingKey = useRef(1);
  const [imageError, setImageError] = useState<string | null>(null);
  const [previewUrl, setPreviewUrl] = useState<string | null>(null);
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
    dialogRef.current?.showModal();
  }, []);

  useEffect(() => {
    void reload().catch((error: unknown) => {
      console.error("attachment load failed", error);
      setImageError(mapAttachmentError(error, t));
    });
  }, [reload, t]);

  // Title-only gate: the Save control is the single validation signal — it
  // stays inert while the title is blank. The Rust/mock validation is a
  // backstop, not the visible path; no inline message, so the layout never
  // shifts between states.
  const canSave = title.trim() !== "";
  const atCap = stored.length + pending.length >= MAX_IMAGES;

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!canSave) return;
    const trimmedTitle = title.trim();
    const trimmedDescription = description.trim();
    // A blank description falls back to the title (create and edit modes), so
    // every stored task keeps content and the backend's non-empty-description
    // invariant holds without any backend change. Edit-mode images are
    // already stored; only the create mode's pending batch rides along.
    const images = editing ? [] : pending.map((item) => item.url);
    void onSave(
      trimmedTitle,
      trimmedDescription !== "" ? trimmedDescription : trimmedTitle,
      images,
    ).then((failure) => {
      // A refused save keeps the view open; an image rejection names its
      // reason below the strip.
      if (failure !== null) setImageError(mapAttachmentError(failure, t));
    });
  }

  // Adds prepared images: a local batch that would pass the cap is refused
  // here with the cap message, and every failure lands below the strip.
  async function addPrepared(sources: string[]) {
    if (sources.length === 0) return;
    if (stored.length + pending.length + sources.length > MAX_IMAGES) {
      setImageError(t("detail.attachment.cap"));
      return;
    }
    setImageError(null);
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
      setImageError(mapAttachmentError(error, t));
    } finally {
      setBusy(false);
    }
  }

  // The add tile: platform picker, prepared client-side, then through the
  // same path as a paste.
  async function handleAdd() {
    setImageError(null);
    try {
      const picked = await api.pickAttachmentImages();
      if (picked) await addPrepared(picked);
    } catch (error) {
      setImageError(mapAttachmentError(error, t));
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
    setImageError(null);
    void (async () => {
      setBusy(true);
      try {
        const sources: string[] = [];
        for (const file of files) sources.push(await prepareAttachmentFile(file));
        await addPrepared(sources);
      } catch (error) {
        setImageError(mapAttachmentError(error, t));
      } finally {
        setBusy(false);
      }
    })();
  }

  // Removal takes effect at once and without confirmation: edit mode drops
  // the stored row, create mode drops the pending entry.
  async function removeImage(item: { kind: "stored"; attachment: AttachmentDto } | { kind: "pending"; key: number }) {
    setImageError(null);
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
      setImageError(mapAttachmentError(error, t));
    } finally {
      setBusy(false);
    }
  }

  // A thumbnail opens the preview: the fetched content when it is here, one
  // on-demand read otherwise.
  async function openStoredPreview(id: number) {
    const known = contents[id];
    if (known !== undefined) {
      setPreviewUrl(known);
      return;
    }
    if (taskId === null) return;
    try {
      setPreviewUrl(await api.getTaskAttachment(taskId, id));
    } catch (error) {
      setImageError(mapAttachmentError(error, t));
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
    <dialog
      ref={dialogRef}
      onClose={onClose}
      // Light dismiss: backdrop clicks close the dialog natively.
      {...({ closedby: "any" } as object)}
      aria-labelledby="detail-title-label"
      onPaste={handlePaste}
      className="m-auto w-[39rem] max-w-[90vw] rounded-2xl border border-line bg-sunken p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <form
        onSubmit={handleSubmit}
        // Ctrl+Enter saves from either field: requestSubmit keeps the existing
        // handler and the blank-title gate the single source of truth, so a
        // blank title saves nothing and the view stays open.
        onKeyDown={(e) => {
          if (e.ctrlKey && e.key === "Enter") {
            e.preventDefault();
            if (canSave) e.currentTarget.requestSubmit();
          }
        }}
      >
        <label
          id="detail-title-label"
          className="mb-1 block text-xs font-medium text-muted"
          htmlFor="detail-title-field"
        >
          {t("detail.titleField")}
        </label>
        <input
          id="detail-title-field"
          autoFocus
          required
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          // Enter navigates to the description instead of submitting the form
          // implicitly; the caret lands at the end of the existing text.
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            e.preventDefault();
            const desc = descRef.current;
            if (!desc) return;
            desc.focus();
            desc.setSelectionRange(desc.value.length, desc.value.length);
          }}
          className="detail-focus w-full rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink"
        />
        <label className="mt-2 mb-1 block text-xs font-medium text-muted" htmlFor="detail-description-field">
          {t("detail.descriptionField")}
        </label>
        {/* The scroll lives here, outside the text zone: this wrapper is the
            scroll view (sunken, like the dialog card), the textarea grows with
            its content (field-sizing) and the image strip sits inside it, so a
            long description and the thumbnails scroll together. */}
        <div className="max-h-72 overflow-y-auto rounded-lg bg-sunken py-0.5 pr-0.5">
          <textarea
            ref={descRef}
            id="detail-description-field"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            className="detail-focus block min-h-30 w-full resize-none rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink field-sizing-content"
          />
          {/* The attachment strip: present in both states, empty tasks
              included; the add tile closes the row and is inert at the cap. */}
          <div className="flex flex-wrap gap-2 p-2">
            {stored.map((attachment) => (
              <div key={attachment.id} className="relative">
                <button
                  type="button"
                  onClick={() => void openStoredPreview(attachment.id)}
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
            {pending.map((item) => (
              <div key={item.key} className="relative">
                <button
                  type="button"
                  onClick={() => setPreviewUrl(item.url)}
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
        </div>
        {/* The error renders below the strip: nothing above moves when a
            message appears, so the fields stay put. */}
        {imageError && (
          <p className="mt-2 text-xs text-danger" role="alert">
            {imageError}
          </p>
        )}

        <div className="mt-4 flex items-end justify-between">
          {editing ? (
            <button
              type="button"
              onClick={() => confirmRef.current?.showModal()}
              aria-label={t("detail.delete")}
              title={t("detail.delete")}
              className="grid size-10 place-items-center rounded-xl border border-line text-danger hover:bg-sunken"
            >
              <TrashIcon className="size-5" />
            </button>
          ) : (
            <span />
          )}
          {/* The hint is always rendered, so toggling the save control's active
              state never moves the layout. */}
          <div className="flex flex-col items-end gap-1">
            <p className="text-xs text-muted">{t("detail.shortcutHint")}</p>
            <button
              type="submit"
              disabled={!canSave}
              className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-on-accent disabled:cursor-not-allowed disabled:opacity-50"
            >
              {t("detail.save")}
            </button>
          </div>
        </div>
      </form>

      {editing && (
        <dialog
          ref={confirmRef}
          aria-labelledby="detail-confirm-title"
          className="m-auto w-80 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
        >
          <h2 id="detail-confirm-title" className="mb-2 text-base font-semibold">
            {t("dialog.deleteTask.title")}
          </h2>
          <p className="text-sm text-muted">{t("dialog.deleteTask.body")}</p>
          <div className="mt-4 flex justify-end gap-2">
            <button
              type="button"
              autoFocus
              onClick={() => confirmRef.current?.close()}
              className="detail-focus rounded-lg border border-line px-3 py-1.5 text-sm"
            >
              {t("dialog.action.cancel")}
            </button>
            <button
              type="button"
              onClick={() => {
                confirmRef.current?.close();
                onDelete();
              }}
              className="detail-focus rounded-lg bg-danger px-3 py-1.5 text-sm font-medium text-white"
            >
              {t("dialog.deleteTask.confirm")}
            </button>
          </div>
        </dialog>
      )}

      {previewUrl !== null && (
        <ImagePreview
          url={previewUrl}
          closeLabel={t("detail.attachment.previewClose")}
          onClose={() => setPreviewUrl(null)}
        />
      )}
    </dialog>
  );
}

// The nested preview: a second <dialog> — the same pattern the delete
// confirmation uses — so Escape closes the preview only and the detail view
// stays open underneath with its fields unchanged.
function ImagePreview({
  url,
  closeLabel,
  onClose,
}: {
  url: string;
  closeLabel: string;
  onClose(): void;
}) {
  const ref = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    ref.current?.showModal();
  }, []);

  return (
    <dialog
      ref={ref}
      onClose={onClose}
      {...({ closedby: "any" } as object)}
      aria-label={closeLabel}
      className="m-auto rounded-xl border border-line bg-sunken p-1 shadow-xl backdrop:bg-black/60"
    >
      {/* The image keeps its aspect ratio within 90vw/85vh of the viewport. */}
      <img src={url} alt="" className="block max-h-[85vh] max-w-[90vw] object-contain" />
      <button
        type="button"
        onClick={() => ref.current?.close()}
        aria-label={closeLabel}
        title={closeLabel}
        className="detail-focus absolute -top-2 -right-2 grid size-6 place-items-center rounded-full border border-line bg-raised text-ink shadow"
      >
        <CloseIcon className="size-3.5" />
      </button>
    </dialog>
  );
}
