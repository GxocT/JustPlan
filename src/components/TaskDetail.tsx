import { useEffect, useRef, useState } from "react";
import { useT } from "../i18n";
import type { TaskDto } from "../types";

// App state driving the overlay: edit an existing task, or create a new one
// from the Backlog "+". There is no close control; Escape and a backdrop
// click dismiss through the dialog, and a successful save closes it (App).
export type DetailState = { mode: "edit"; task: TaskDto } | { mode: "create" };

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
  const editing = detail.mode === "edit";
  const [title, setTitle] = useState(editing ? detail.task.title : "");
  const [description, setDescription] = useState(
    editing ? (detail.task.description ?? "") : "",
  );

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  // Mandatory-field gate: the Save control stays inert while either field
  // is blank, so the Rust/mock validation is a backstop, not the visible path.
  const canSave = title.trim() !== "" && description.trim() !== "";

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
      className="outline-none m-auto w-[26rem] rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <div className="mb-3">
        <h1 id="detail-title" className="text-base font-semibold">
          {editing ? detail.task.title : t("detail.createTitle")}
        </h1>
      </div>

      <form onSubmit={handleSubmit}>
        <label className="mb-1 block text-xs font-medium text-muted" htmlFor="detail-title-field">
          {t("detail.titleField")}
        </label>
        <input
          id="detail-title-field"
          autoFocus
          required
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          className="detail-focus w-full rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
        />
        <p
          aria-live="polite"
          className={canSave ? "invisible mt-1 text-xs" : "mt-1 text-xs text-muted"}
        >
          {canSave ? "" : t("detail.fieldsRequired")}
        </p>

        <label className="mt-2 mb-1 block text-xs font-medium text-muted" htmlFor="detail-description-field">
          {t("detail.descriptionField")}
        </label>
        <textarea
          id="detail-description-field"
          required
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          rows={4}
          className="detail-focus w-full resize-none rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
        />

        <div className="mt-4 flex items-center justify-between">
          {editing ? (
            <button
              type="button"
              onClick={() => confirmRef.current?.showModal()}
              className="rounded-lg border border-danger px-3 py-1.5 text-sm font-medium text-danger hover:bg-sunken"
            >
              {t("detail.delete")}
            </button>
          ) : (
            <span />
          )}
          <button
            type="submit"
            disabled={!canSave}
            className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-white disabled:cursor-not-allowed disabled:opacity-50"
          >
            {t("detail.save")}
          </button>
        </div>
      </form>

      {editing && (
        <dialog
          ref={confirmRef}
          aria-labelledby="detail-confirm-title"
          className="outline-none m-auto w-80 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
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
