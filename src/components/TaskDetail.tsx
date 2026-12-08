import { useEffect, useRef, useState } from "react";
import { useT } from "../i18n";
import type { TaskDto, TaskStatus } from "../types";
import { TrashIcon } from "./Icons";

// App state driving the overlay: edit an existing task, or create a new one
// from the Backlog "+" or a board context menu. There is no close control;
// Escape and a backdrop click dismiss through the dialog, and a successful
// save closes it (App).
export type DetailState =
  | { mode: "edit"; task: TaskDto }
  | { mode: "create"; targetStatus?: TaskStatus };

interface TaskDetailProps {
  detail: DetailState;
  onClose(): void;
  // Returns false when a layer rejected the save; the view stays open.
  onSave(title: string, description: string): Promise<boolean>;
  onDelete(): void;
}

// Detail is an overlay: closing it always returns to the view it was opened from.
export function TaskDetail({ detail, onClose, onSave, onDelete }: TaskDetailProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const confirmRef = useRef<HTMLDialogElement>(null);
  const descRef = useRef<HTMLTextAreaElement>(null);
  const editing = detail.mode === "edit";
  const [title, setTitle] = useState(editing ? detail.task.title : "");
  const [description, setDescription] = useState(
    editing ? (detail.task.description ?? "") : "",
  );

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
    // A blank description falls back to the title (create and edit modes), so
    // every stored task keeps content and the backend's non-empty-description
    // invariant holds without any backend change.
    void onSave(
      trimmedTitle,
      trimmedDescription !== "" ? trimmedDescription : trimmedTitle,
    );
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      // Light dismiss: backdrop clicks close the dialog natively.
      {...({ closedby: "any" } as object)}
      aria-labelledby="detail-title"
      className="m-auto w-[26rem] rounded-2xl border border-line bg-sunken p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <div className="mb-3">
        <h1 id="detail-title" className="text-base font-semibold">
          {editing ? detail.task.title : t("detail.createTitle")}
        </h1>
      </div>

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
        <label className="mb-1 block text-xs font-medium text-muted" htmlFor="detail-title-field">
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
            scroll view (sunken, like the dialog card), and the textarea grows
            with its content (field-sizing) so no scrollbar ever appears inside
            it. Right gutter pr-0.5 mirrors the dashboard column scroller
            (p-0.5): the same gap between the scrollbar and the content card.
            Left stays flush (no padding) so the field aligns with the other
            fields, like the dashboard cards align with the column header. */}
        <div className="max-h-48 overflow-y-auto rounded-lg bg-sunken py-0.5 pr-0.5">
          <textarea
            ref={descRef}
            id="detail-description-field"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            className="detail-focus block min-h-20 w-full resize-none rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink field-sizing-content"
          />
        </div>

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
    </dialog>
  );
}