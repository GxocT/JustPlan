import { useEffect, useRef, useState } from "react";
import { api, onAgentEvent, onMcpChanged } from "../api";
import { useI18n } from "../i18n";
import type { AgentStatusDto, TaskMessageDto } from "../types";

interface AgentChatProps {
  taskId: number;
  // The task's live agent state: pending permission requests render in the
  // thread as question messages with their inline controls. Absent while the
  // integration is off or the state has not resolved.
  agentStatus: AgentStatusDto | undefined;
  // Called after a user action was delivered (permission reply, ask answer
  // or composer follow-up): the parent re-resolves the statuses, which
  // retires the question and moves the card back to its session-derived
  // state.
  onStatusRefresh(): void;
}

// The Agent tab's chat: the task's thread with role and time per message,
// permission questions with their inline allow-once/reject controls, ask
// questions with their answer control, and the composer that sends a
// follow-up on Enter (Shift+Enter a line break, Ctrl+Enter sends too). The
// thread reads from the local database — it stays readable without the
// service — while sending requires it and its refusal shows here without
// touching the thread.
export function AgentChat({ taskId, agentStatus, onStatusRefresh }: AgentChatProps) {
  const { t, localeTag } = useI18n();
  const [messages, setMessages] = useState<TaskMessageDto[]>([]);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [replyingId, setReplyingId] = useState<string | null>(null);
  // The ask lifecycle's per-question state: the draft text and the in-flight
  // question id, so two pending questions never share a draft.
  const [answerDrafts, setAnswerDrafts] = useState<Record<string, string>>({});
  const [answeringId, setAnsweringId] = useState<string | null>(null);
  const [answerError, setAnswerError] = useState<string | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const formRef = useRef<HTMLFormElement>(null);

  const refresh = () =>
    api
      .listTaskMessages(taskId)
      .then((list) => {
        setMessages(list);
      })
      .catch((error) => {
        // The thread keeps what it has; the failure is logged, never silent.
        console.error("thread load failed", error);
      });

  // The thread loads on open and refreshes on every agent event of this
  // task: a reply lands through the backfill the execution-end frame
  // triggers, and the event is the only signal the view gets. The change
  // notification brings the ask question in: `agent_ask` writes the row and
  // advances the revision, and this is the view's signal to re-read.
  useEffect(() => {
    let cancelled = false;
    const load = () =>
      void api
        .listTaskMessages(taskId)
        .then((list) => {
          if (!cancelled) setMessages(list);
        })
        .catch((error) => {
          console.error("thread load failed", error);
        });
    load();
    const unsubscribeEvents = onAgentEvent((payload) => {
      // Status pushes carry no new thread rows; the event frames do — a
      // reply lands through the backfill an execution-end frame triggers.
      if (payload.kind !== "event" || payload.taskId !== taskId) return;
      load();
    });
    const unsubscribeChanges = onMcpChanged(() => {
      load();
    });
    return () => {
      cancelled = true;
      unsubscribeEvents();
      unsubscribeChanges();
    };
  }, [taskId]);

  // Auto-scroll to the newest message: the view pins to the bottom whenever
  // the thread or the question set changes.
  useEffect(() => {
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [messages, agentStatus]);

  const timeFormat = new Intl.DateTimeFormat(localeTag, {
    hour: "2-digit",
    minute: "2-digit",
  });

  async function send(event: React.FormEvent) {
    event.preventDefault();
    const text = draft.trim();
    if (text === "" || sending) return;
    setSending(true);
    try {
      await api.agentSendFollowUp(taskId, text);
      // Sent: the composer clears and the thread refetches — the send is
      // persisted before it resolves, so the fetch carries the new row.
      setDraft("");
      setSendError(null);
      await refresh();
      // A delivered reply resolves every pending ask question of the task:
      // refresh the card back to its session-derived status immediately.
      onStatusRefresh();
    } catch (error) {
      // Undeliverable: the error shows and the thread stays unchanged —
      // the send never entered it (spec).
      console.error("follow-up rejected", error);
      setSendError(t("detail.agent.sendError"));
    } finally {
      setSending(false);
    }
  }

  async function reply(requestId: string, allow: boolean) {
    if (replyingId !== null) return;
    setReplyingId(requestId);
    try {
      await api.agentReplyPermission(taskId, requestId, allow);
      // Applied or stale alike: the parent's resync retires the question.
      onStatusRefresh();
    } catch (error) {
      console.error("permission reply rejected", error);
    } finally {
      setReplyingId(null);
    }
  }

  // The ask lifecycle's answer: the text goes out through the follow-up
  // route and every pending question is resolved only once the delivery
  // succeeded. An undeliverable answer leaves questions pending with the
  // error visible (spec); a delivered one clears the controls and the parent
  // resyncs the card back to its session-derived state.
  async function answer(questionId: string, event: React.FormEvent) {
    event.preventDefault();
    const text = (answerDrafts[questionId] ?? "").trim();
    if (text === "" || answeringId !== null) return;
    setAnsweringId(questionId);
    setAnswerError(null);
    try {
      await api.agentAnswerQuestion(questionId, text);
      setAnswerDrafts((prev) => {
        const next = { ...prev };
        delete next[questionId];
        return next;
      });
      await refresh();
      onStatusRefresh();
    } catch (error) {
      console.error("answer rejected", error);
      setAnswerError(t("detail.agent.answerError"));
    } finally {
      setAnsweringId(null);
    }
  }

  if (messages.length === 0) {
    // A task without a thread: the empty state and no composer (spec).
    return <p className="py-8 text-center text-sm text-muted">{t("detail.agent.empty")}</p>;
  }

  const permissions = agentStatus?.permissions ?? [];

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div
        ref={scrollRef}
        className="mt-2 min-h-0 flex-1 space-y-2 overflow-y-auto rounded-lg bg-sunken p-2"
      >
        {messages.map((message) => {
          const pendingAsk =
            message.kind === "ask_question" && message.answeredAt === null;
          return (
            <div
              key={message.id}
              className={
                message.role === "user"
                  ? "rounded-lg border-l-2 border-accent bg-raised px-3 py-2 text-sm"
                  : // The agent's edge mirrors the user's left border on the
                    // right, in the board's blue slot: same marker language,
                    // own hue.
                    "rounded-lg border-r-2 border-col-5 bg-raised px-3 py-2 text-sm"
              }
            >
              <div className="flex items-baseline justify-between gap-2">
                <span className="text-xs font-medium text-muted">
                  {message.role === "user"
                    ? t("detail.agent.role.user")
                    : t("detail.agent.role.agent")}
                </span>
                <span className="text-xs text-muted">{timeFormat.format(message.createdAt)}</span>
              </div>
              <p className="mt-0.5 break-words whitespace-pre-wrap">{message.text}</p>
              {pendingAsk && (
                <form
                  onSubmit={(e) => answer(message.id, e)}
                  className="mt-2 flex items-end gap-2"
                >
                  <textarea
                    aria-label={t("detail.agent.answer")}
                    placeholder={t("detail.agent.answer")}
                    value={answerDrafts[message.id] ?? ""}
                    onChange={(e) =>
                      setAnswerDrafts((prev) => ({ ...prev, [message.id]: e.target.value }))
                    }
                    // Enter submits, Shift+Enter a line break — the same
                    // IME-safe contract as the composer: an IME-confirming
                    // Enter never submits mid-conversion.
                    onKeyDown={(e) => {
                      if (e.key !== "Enter" || e.shiftKey) return;
                      e.preventDefault();
                      e.stopPropagation();
                      if (e.nativeEvent.isComposing) return;
                      e.currentTarget.form?.requestSubmit();
                    }}
                    className="detail-focus block max-h-30 min-h-9 w-full flex-1 resize-none rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink field-sizing-content"
                  />
                  <button
                    type="submit"
                    disabled={answeringId !== null}
                    className="rounded-lg bg-accent px-3 py-2 text-sm font-medium text-on-accent disabled:cursor-not-allowed disabled:opacity-50"
                  >
                    {t("detail.agent.answer")}
                  </button>
                </form>
              )}
              {message.kind === "ask_question" && message.answeredAt !== null && (
                <p className="mt-1 text-xs text-muted">{t("detail.agent.answered")}</p>
              )}
            </div>
          );
        })}
        {permissions.map((request) => (
          <div
            key={request.id}
            className="rounded-lg border border-line bg-raised px-3 py-2 text-sm"
          >
            <p className="text-xs font-medium text-muted">{t("agent.approval.title")}</p>
            <p className="mt-1 break-all">{request.action}</p>
            {request.resources.length > 0 && (
              <ul className="mt-0.5 list-disc space-y-0.5 pl-4">
                {request.resources.map((resource, index) => (
                  <li key={`${request.id}-${index}`} className="break-all text-muted">
                    {resource}
                  </li>
                ))}
              </ul>
            )}
            {request.message && <p className="mt-0.5 text-muted">{request.message}</p>}
            <div className="mt-2 flex justify-end gap-2">
              <button
                type="button"
                disabled={replyingId !== null}
                onClick={() => reply(request.id, false)}
                className="rounded-lg border border-danger px-3 py-1 text-sm font-medium text-danger hover:bg-sunken disabled:cursor-not-allowed disabled:opacity-50"
              >
                {t("agent.approval.reject")}
              </button>
              <button
                type="button"
                disabled={replyingId !== null}
                onClick={() => reply(request.id, true)}
                className="rounded-lg bg-accent px-3 py-1 text-sm font-medium text-on-accent disabled:cursor-not-allowed disabled:opacity-50"
              >
                {t("agent.approval.allowOnce")}
              </button>
            </div>
          </div>
        ))}
      </div>

      <form
        ref={formRef}
        onSubmit={send}
        className="mt-2 flex shrink-0 items-end gap-2"
      >
        <textarea
          aria-label={t("detail.agent.composer")}
          placeholder={t("detail.agent.composer")}
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          // Enter sends and clears; Shift+Enter inserts a line break;
          // Ctrl+Enter sends instead of leaving an edit mode — the stop keeps
          // the card's handlers out. An IME-confirming Enter never submits
          // mid-conversion (isComposing).
          onKeyDown={(e) => {
            if (e.key !== "Enter" || e.shiftKey) return;
            e.preventDefault();
            e.stopPropagation();
            if (e.nativeEvent.isComposing) return;
            formRef.current?.requestSubmit();
          }}
          className="detail-focus block max-h-30 min-h-9 w-full flex-1 resize-none rounded-lg border border-line bg-raised px-3 py-2 text-sm text-ink field-sizing-content"
        />
        <button
          type="submit"
          disabled={sending}
          aria-label={t("detail.agent.send")}
          title={t("detail.agent.send")}
          className="detail-focus rounded-lg bg-accent px-3 py-2 text-sm font-medium text-on-accent disabled:cursor-not-allowed disabled:opacity-50"
        >
          {t("detail.agent.send")}
        </button>
      </form>
      {sendError && (
        <p role="alert" className="mt-2 text-xs text-danger">
          {sendError}
        </p>
      )}
      {answerError && (
        <p role="alert" className="mt-2 text-xs text-danger">
          {answerError}
        </p>
      )}
    </div>
  );
}
