import { useEffect, useRef, useState } from "react";
import { useT } from "../i18n";
import type { AgentStatusDto } from "../types";

interface AgentApprovalDialogProps {
  // The waiting task's current status; `permissions[0]` is the request shown.
  // Several pending requests are presented one at a time — the parent passes
  // the next one as the status refreshes.
  status: AgentStatusDto;
  // The task's title when the board holding it is visible; the dialog works
  // without it (a task of another project still needs its decision).
  taskTitle: string | null;
  // Resolves false when the service rejects the reply; the dialog stays open.
  onReply(allow: boolean): Promise<boolean>;
  onClose(): void;
}

// The permission approval overlay: names the action and the resources the
// agent wants to touch and offers the two decisions this change supports —
// allow once or reject ("always" is deliberately not offered). A reply the
// service reports as already resolved is stale: the parent treats it as done
// and the overlay closes, never as an error.
export function AgentApprovalDialog({
  status,
  taskTitle,
  onReply,
  onClose,
}: AgentApprovalDialogProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const [replying, setReplying] = useState(false);
  const request = status.permissions[0];

  useEffect(() => {
    dialogRef.current?.showModal();
  }, []);

  if (!request) return null;

  async function reply(allow: boolean) {
    if (replying) return;
    setReplying(true);
    const ok = await onReply(allow);
    setReplying(false);
    // Applied or stale: the decision is done — close through the parent's
    // dismiss; the status refresh advances to the next request or unmounts
    // the overlay. A rejected reply keeps the dialog open for a retry.
    if (ok) onClose();
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      // Light dismiss like the other dialogs: a backdrop click or Escape
      // drops the request from the overlay until its set changes.
      {...({ closedby: "any" } as object)}
      aria-labelledby="agent-approval-title"
      className="m-auto w-[26rem] rounded-2xl border border-line bg-raised p-4 text-ink shadow-xl backdrop:bg-black/40"
    >
      <h1 id="agent-approval-title" className="text-base font-semibold">
        {t("agent.approval.title")}
      </h1>
      {taskTitle && (
        <p className="mt-0.5 truncate text-sm text-muted">{taskTitle}</p>
      )}

      <div className="mt-3 space-y-2">
        <div>
          <span className="mb-0.5 block text-xs font-medium text-muted">
            {t("agent.approval.action")}
          </span>
          <p className="break-all text-sm">{request.action}</p>
        </div>
        {request.resources.length > 0 && (
          <div>
            <span className="mb-0.5 block text-xs font-medium text-muted">
              {t("agent.approval.resources")}
            </span>
            <ul className="list-disc space-y-0.5 pl-4">
              {request.resources.map((resource, index) => (
                <li key={`${request.id}-${index}`} className="break-all text-sm">
                  {resource}
                </li>
              ))}
            </ul>
          </div>
        )}
        {request.message && (
          <p className="text-sm text-muted">{request.message}</p>
        )}
      </div>

      <div className="mt-4 flex justify-end gap-2">
        <button
          type="button"
          disabled={replying}
          onClick={onClose}
          className="rounded-lg border border-line px-3 py-1.5 text-sm disabled:cursor-not-allowed disabled:opacity-50"
        >
          {t("dialog.action.cancel")}
        </button>
        <button
          type="button"
          disabled={replying}
          onClick={() => reply(false)}
          className="rounded-lg border border-danger px-3 py-1.5 text-sm font-medium text-danger hover:bg-sunken disabled:cursor-not-allowed disabled:opacity-50"
        >
          {t("agent.approval.reject")}
        </button>
        <button
          type="button"
          autoFocus
          disabled={replying}
          onClick={() => reply(true)}
          className="rounded-lg bg-accent px-3 py-1.5 text-sm font-medium text-on-accent disabled:cursor-not-allowed disabled:opacity-50"
        >
          {t("agent.approval.allowOnce")}
        </button>
      </div>
    </dialog>
  );
}