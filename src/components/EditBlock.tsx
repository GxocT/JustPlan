import type { ReactNode } from "react";
import { PencilIcon } from "./Icons";

interface EditBlockProps {
  // The card owns which block edits and the draft; the block only renders
  // the read surface and the editor. The commit controls live in the card's
  // footer, beside Close.
  editing: boolean;
  onEdit(): void;
  editLabel: string;
  read: ReactNode;
  edit: ReactNode;
}

// One click-to-edit block: the read/edit switch and the pencil, shared by
// the title and the description so both behave identically.
export function EditBlock({ editing, onEdit, editLabel, read, edit }: EditBlockProps) {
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
  return <div>{edit}</div>;
}