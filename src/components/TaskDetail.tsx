import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import type { TaskDto } from "../types";
import { CloseIcon } from "./Icons";

interface TaskDetailProps {
  task: TaskDto;
  onClose(): void;
  // Returns false when the backend rejected the title; the view stays open.
  onSave(title: string, description: string | null): Promise<boolean>;
  onDelete(): void;
}

// Detail is an overlay: closing it always returns to the view it was opened from.
export function TaskDetail({ task, onClose, onSave, onDelete }: TaskDetailProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const confirmRef = useRef<HTMLDialogElement>(null);
  const [title, setTitle] = useState(task.title);
  const [description, setDescription] = useState(task.description ?? "");
  const [error, setError] = useState("");

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    const trimmed = title.trim();
    if (trimmed === "") {
      setError(t("detail.titleRequired"));
      return;
    }
    const ok = await onSave(trimmed, description.trim() === "" ? null : description.trim());
    if (ok) setError("");
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      aria-labelledby="detail-title"
      className="m-auto w-[26rem] rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <div className="mb-3 flex items-center justify-between">
        <h1 id="detail-title" className="text-base font-semibold">
          {task.title}
        </h1>
        <button
          type="button"
          aria-label={t("detail.close")}
          onClick={onClose}
          className="grid size-8 place-items-center rounded-lg text-muted hover:bg-sunken hover:text-ink"
        >
          <CloseIcon className="size-4" />
        </button>
      </div>

      <form onSubmit={handleSubmit}>
        <label className="mb-1 block text-xs font-medium text-muted" htmlFor="detail-title-field">
          {t("detail.titleField")}
        </label>
        <input
          id="detail-title-field"
          autoFocus
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          className="w-full rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
        />
        <p aria-live="polite" className={error ? "mt-1 text-xs text-danger" : "invisible mt-1 text-xs"}>
          {error}
        </p>

        <label className="mt-2 mb-1 block text-xs font-medium text-muted" htmlFor="detail-description-field">
          {t("detail.descriptionField")}
        </label>
        <textarea
          id="detail-description-field"
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          rows={4}
          className="w-full resize-none rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
        />

        <div className="mt-4 flex items-center justify-between">
          <button
            type="button"
            onClick={() => confirmRef.current?.showModal()}
            className="rounded-lg border border-danger px-3 py-1.5 text-sm font-medium text-danger hover:bg-sunken"
          >
            {t("detail.delete")}
          </button>
          <div className="flex gap-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg border border-line px-3 py-1.5 text-sm"
            >
              {t("detail.close")}
            </button>
            <button type="submit" className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-white">
              {t("detail.save")}
            </button>
          </div>
        </div>
      </form>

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
            className="rounded-lg border border-line px-3 py-1.5 text-sm"
          >
            {t("dialog.action.cancel")}
          </button>
          <button
            type="button"
            onClick={() => {
              confirmRef.current?.close();
              onDelete();
            }}
            className="rounded-lg bg-danger px-3 py-1.5 text-sm font-medium text-white"
          >
            {t("dialog.deleteTask.confirm")}
          </button>
        </div>
      </dialog>
    </dialog>
  );
}
