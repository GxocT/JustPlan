import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import { PencilIcon } from "./Icons";

interface EditBlockProps {
  // The stored value the read renderer shows.
  value: string;
  // The card owns which block edits: entering one discards the other's
  // draft, so at most one block is editable at a time.
  editing: boolean;
  onEdit(): void;
  onCancel(): void;
  // Resolves with null on success; otherwise the message that keeps the
  // block open with its text (a refused save rolls nothing back — the stored
  // value never changed).
  onCommit(next: string): Promise<string | null>;
  // The commit gate, evaluated on the draft: false keeps Save inactive and
  // Enter inert (the blank-title rule).
  canCommit(value: string): boolean;
  // Enter commits like Save (the title block); the description leaves Enter
  // to the field.
  enterCommits?: boolean;
  editLabel: string;
  saveLabel: string;
  cancelLabel: string;
  // The read renderer and the editor. The editor mounts only while editing,
  // so a draft lives exactly as long as the edit: closing the card, Escape,
  // clicking outside and switching tabs all destroy it with the component.
  read: ReactNode;
  editor(props: { value: string; onChange(value: string): void }): ReactNode;
}

// One click-to-edit block: the read/edit switch, the Save and Cancel
// controls, the commit gate and the rollback plumbing, shared by the title
// and the description so both behave identically. The draft is internal —
// unmounting it is the discard — and a refused save keeps the text with the
// reason shown under the controls.
export function EditBlock({
  value,
  editing,
  onEdit,
  onCancel,
  onCommit,
  canCommit,
  enterCommits = false,
  editLabel,
  saveLabel,
  cancelLabel,
  read,
  editor,
}: EditBlockProps) {
  const [draft, setDraft] = useState(value);
  const [error, setError] = useState<string | null>(null);

  // Every entry seeds the draft from the stored value and clears a previous
  // refusal: the block always opens on what is stored, never on a stale edit.
  useEffect(() => {
    if (editing) {
      setDraft(value);
      setError(null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editing]);

  async function commit() {
    if (!canCommit(draft)) return;
    const failure = await onCommit(draft);
    if (failure !== null) setError(failure);
  }

  if (!editing) {
    return (
      <div className="group relative">
        {/* The whole read area is the click target; the pencil is the
            keyboard path to the same transition. */}
        <div
          onClick={onEdit}
          className="min-h-10 cursor-text rounded-lg px-3 py-2 hover:bg-raised/60"
        >
          {read}
        </div>
        <button
          type="button"
          onClick={onEdit}
          aria-label={editLabel}
          title={editLabel}
          className="absolute top-1 right-1 grid size-6 place-items-center rounded-md text-muted hover:bg-sunken hover:text-ink"
        >
          <PencilIcon className="size-3.5" />
        </button>
      </div>
    );
  }

  return (
    <div
      onKeyDown={(e) => {
        if (!enterCommits || e.key !== "Enter") return;
        e.preventDefault();
        void commit();
      }}
    >
      {editor({ value: draft, onChange: setDraft })}
      <div className="mt-2 flex items-center justify-end gap-2">
        <button
          type="button"
          onClick={onCancel}
          className="detail-focus rounded-lg border border-line px-3 py-1.5 text-sm hover:bg-raised"
        >
          {cancelLabel}
        </button>
        <button
          type="button"
          onClick={() => void commit()}
          disabled={!canCommit(draft)}
          className="detail-focus rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-on-accent disabled:cursor-not-allowed disabled:opacity-50"
        >
          {saveLabel}
        </button>
      </div>
      {/* The refusal names its reason under the controls; the block stays in
          editing with the text intact. */}
      {error && (
        <p role="alert" className="mt-2 text-right text-xs text-danger">
          {error}
        </p>
      )}
    </div>
  );
}
