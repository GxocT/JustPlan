export interface ProjectDto {
  id: number;
  name: string;
  label: string;
  colorIndex: number;
  iconImage: string | null;
  // The project's working directory for agent dispatch: where the OpenCode
  // session is created. Unset until configured; the backend validates the
  // path on dispatch, never on save.
  workdir: string | null;
}

export interface TaskDto {
  id: number;
  projectId: number;
  title: string;
  description: string | null;
  status: string;
  position: number;
}

// App state driving the task detail overlay: view an existing task (the view
// card, read-oriented) or create a new one in the column the "+" or the board
// context menu named (the create card, the old form). The two modes route to
// separate components — there is no shared editing form.
export type DetailState =
  | { mode: "view"; task: TaskDto }
  | { mode: "create"; targetStatus: string };

// One stored task attachment as its metadata travels: identity, the sniffed
// content type, the stored size and the order. Image content never rides
// along — the bytes travel solely through the on-demand read.
export interface AttachmentDto {
  id: number;
  taskId: number;
  mime: string;
  byteSize: number;
  // The position in the task's image order, 0-based and gap-free.
  position: number;
  // NULL until a later change decodes images and fills them in.
  width: number | null;
  height: number | null;
}

// One row of the `statuses` table: the board order, the stored key and the
// language-catalog entry the column header resolves.
export interface StatusDto {
  key: string;
  position: number;
  labelKey: string;
}

// One board column: the status it belongs to, the language-catalog entry its
// header resolves and its tasks in board order. The status travels as data
// inside the column, so the board shape never restates the status set.
export interface BoardColumnDto {
  status: string;
  labelKey: string;
  tasks: TaskDto[];
}

// The board payload: one column per status row, in table order.
export interface BoardDto {
  columns: BoardColumnDto[];
}

export interface DatabaseInfoDto {
  directory: string;
  path: string;
}

// Payload of the `mcp:changed` event the backend emits after an agent-driven
// mutation; the UI only uses it to invalidate its caches.
export interface McpChangedEvent {
  kind: "project" | "task" | "task-move";
  projectId: number;
}

export interface McpStatusDto {
  port: number;
  running: boolean;
  endpoint: string;
  error: string | null;
}

// The client's view of its server connection, composed backend-side (the
// server knows nothing about the mode detection). The UI renders the
// server-unavailable state from it; `mode` is a machine code, and the
// backend pushes changes through the `server:state` event.
export interface ServerStatusDto {
  mode: "portable" | "service";
  connected: boolean;
  version: string | null;
  reason: string | null;
}

// One pending permission request on a dispatched session, as the card and
// the approval view see it.
export interface AgentPermissionDto {
  // The service's request id, needed to reply.
  id: string;
  // What the agent wants to do, e.g. `bash`.
  action: string;
  // The resources the action touches.
  resources: string[];
  // The service's human-readable explanation, when it carries one.
  message: string | null;
}

// One mapped task's current agent state, resolved from the service. The
// execution state is derived, never stored: `outcome` is the session's
// terminal result once it reached one (`succeeded`, `failed` or
// `interrupted`), `permissions` the requests the session is waiting on,
// `pendingQuestion` the task's unanswered agent question and `error` why
// the state could not be resolved.
export interface AgentStatusDto {
  taskId: number;
  sessionId: string;
  outcome: string | null;
  permissions: AgentPermissionDto[];
  // The task carries a pending `ask_question` in its thread: the
  // waiting-for-answer state, derived from the database alongside the
  // session state.
  pendingQuestion: boolean;
  error: string | null;
}

// The agent integration state as the settings screen sees it: the stored
// preference pair behind the Agent Integration group. Off by default; the
// provider defaults to OpenCode, the only implemented one today.
export interface AgentIntegrationDto {
  enabled: boolean;
  provider: string;
}

// The outcome of one connection test. `reason` is a stable machine code
// (`not-running`, `invalid-registration`, `unreachable`, `auth-failed`,
// `unsupported-version`, `service-rejected`) which the UI maps to its
// catalog; `version` carries the service version on success and, for an
// unsupported version, the answer's version so the failure can name it.
export interface AgentConnectionDto {
  ok: boolean;
  version: string | null;
  reason: string | null;
}

// Payload of the `agent-event` stream the backend fans out: a stream frame
// of a mapped session, or a resolved status push (startup and resync).
export type AgentEventPayload =
  | { kind: "event"; taskId: number; event: string; data: Record<string, unknown> }
  | { kind: "status"; status: AgentStatusDto };

// Runtime-only unseen attention counts: non-zero per-project counts keyed by
// project id and their sum (the Windows taskbar total).
export interface AgentAttentionSnapshotDto {
  counts: Record<string, number>;
  total: number;
}

// Payload of the `agent-attention` event. `chime` means a qualifying
// attention transition occurred, not that a count changed.
export type AgentAttentionEventPayload = AgentAttentionSnapshotDto & {
  chime: boolean;
};

// One row of a task's agent-chat thread, as the server stores and the Agents
// tab renders it: the role and the optional kind, the text and the creation
// time. `sessionId` names the session a message came from; local-only rows
// carry none. An `ask_question` carries its pending lifecycle in
// `answeredAt`: null while the question waits for the user's answer.
export interface TaskMessageDto {
  id: string;
  taskId: number;
  sessionId: string | null;
  role: "user" | "agent" | "system";
  kind: "prompt" | "reply" | "question" | "error" | "ask_question" | null;
  text: string;
  answeredAt: number | null;
  createdAt: number;
}
