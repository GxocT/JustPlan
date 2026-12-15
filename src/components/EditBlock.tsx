import type { ReactNode } from "react";
import { CheckIcon, PencilIcon } from "./Icons";

interface EditBlockProps {
  // The card owns which block edits and the draft; the block only renders
  // the read surface and the editor. Saving is automatic — leaving the
  // block (click outside, the checkmark, blur, Enter) just flushes.
  editing: boolean;
  onEdit(): void;
  editLabel: string;
  // The edit-mode corner action: the pencil becomes the checkmark, and
  // clicking it leaves edit mode exactly like clicking the card background.
  onDone(): void;
  doneLabel: string;
  read: ReactNode;
  edit: ReactNode;
}

// One click-to-edit block: the read/edit switch and the corner icon, shared
// by the title and the description so both behave identically.
export function EditBlock({ editing, onEdit, editLabel, onDone, doneLabel, read, edit }: EditBlockProps) {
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
          className="absolute top-1 right-1 grid size-6 place-items-center rounded-lg text-muted hover:bg-sunken hover:text-ink"
        >
          <PencilIcon className="size-3.5" />
        </button>
      </div>
    );
  }
  return (
    <div className="relative">
      {edit}
      {/* The pencil's corner, now the checkmark: same spot, and its click
          leaves edit mode like any click outside the field. */}
      <button
        type="button"
        onClick={onDone}
        aria-label={doneLabel}
        title={doneLabel}
        className="absolute top-1 right-1 grid size-6 place-items-center rounded-lg text-muted hover:bg-sunken hover:text-ink"
      >
        <CheckIcon className="size-3.5" />
      </button>
    </div>
  );
}