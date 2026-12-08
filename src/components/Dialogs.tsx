import { useEffect, useRef, useState } from "react";
import { useT } from "../i18n";
import { isValidProjectName } from "../utils";

interface NameDialogProps {
  onClose(): void;
  onSubmit(name: string): void;
}

// Project creation: an invalid name keeps the dialog open for correction.
// Renaming, deletion, color and image all live in the project settings dialog.
export function NameDialog({ onClose, onSubmit }: NameDialogProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const submitted = useRef(false);
  const [name, setName] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (submitted.current) return;
    if (!isValidProjectName(name)) {
      setError(t("dialog.name.tooShort"));
      return;
    }
    submitted.current = true;
    onSubmit(name.trim());
    onClose();
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      aria-labelledby="name-dialog-title"
      className="m-auto w-80 rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <h1 id="name-dialog-title" className="mb-3 text-base font-semibold">
        {t("dialog.addProject.title")}
      </h1>
      <form onSubmit={handleSubmit}>
        <input
          autoFocus
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder={t("dialog.name.placeholder")}
          aria-label={t("dialog.name.placeholder")}
          className="w-full rounded-lg border border-line bg-input px-3 py-2 text-sm text-ink"
        />
        <p id="name-dialog-error" aria-live="polite" className={cnError(error)}>
          {error}
        </p>
        <div className="mt-3 flex justify-end gap-2">
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg border border-line px-3 py-1.5 text-sm"
          >
            {t("dialog.action.cancel")}
          </button>
          <button
            type="submit"
            className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-on-accent"
          >
            {t("dialog.action.save")}
          </button>
        </div>
      </form>
    </dialog>
  );
}

function cnError(error: string): string {
  return error ? "mt-1 text-xs text-danger" : "invisible mt-1 text-xs";
}
