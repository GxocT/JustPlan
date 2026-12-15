import { useEffect, useRef, useState } from "react";
import { useT } from "../i18n";
import {
  AttachmentStrip,
  mapAttachmentError,
  type AttachmentStripHandle,
} from "./AttachmentStrip";

interface TaskCreateProps {
  onClose(): void;
  // Resolves with null on success; otherwise the rejection's message, which
  // the view renders below the strip. The view stays open when the save is
  // refused (App closes it on success).
  onSave(title: string, description: string, images: string[]): Promise<string | null>;
}

// The create card: today's detail form verbatim — title input, description
// textarea, the attachment strip, Save with its always-visible hint, and the
// two keys (Ctrl+Enter saves, Enter moves to the description). Creation is
// the only job here; an existing task opens the view card instead.
export function TaskCreate({ onClose, onSave }: TaskCreateProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const descRef = useRef<HTMLTextAreaElement>(null);
  const stripRef = useRef<AttachmentStripHandle>(null);
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  // A refused creation (or a rejected image) names its reason below the
  // strip; the card stays open with its fields and pending images.
  const [imageError, setImageError] = useState<string | null>(null);

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  // Title-only gate: the Save control is the single validation signal — it
  // stays inert while the title is blank. The Rust/mock validation is a
  // backstop, not the visible path; no inline message, so the layout never
  // shifts between states.
  const canSave = title.trim() !== "";

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!canSave) return;
    const trimmedTitle = title.trim();
    const trimmedDescription = description.trim();
    // A blank description falls back to the title, so every stored task
    // keeps content and the backend's non-empty-description invariant holds
    // without any backend change. The images are the strip's pending batch:
    // they commit together with the task.
    const images = stripRef.current?.pendingUrls() ?? [];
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

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      // The engine delivers the cancel event to every open modal dialog, so
      // while the preview is stacked on top the detail refuses it: Escape
      // belongs to the lightbox, and the detail stays put underneath.
      onCancel={(e) => {
        if (stripRef.current?.previewOpen()) e.preventDefault();
      }}
      // Light dismiss: backdrop clicks close the dialog natively.
      {...({ closedby: "any" } as object)}
      aria-labelledby="detail-title-label"
      onPaste={(e) => stripRef.current?.paste(e)}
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
          <AttachmentStrip taskId={null} onError={setImageError} ref={stripRef} />
        </div>
        {/* The error renders below the strip: nothing above moves when a
            message appears, so the fields stay put. */}
        {imageError && (
          <p className="mt-2 text-xs text-danger" role="alert">
            {imageError}
          </p>
        )}

        <div className="mt-4 flex items-end justify-between">
          <span />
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
    </dialog>
  );
}
