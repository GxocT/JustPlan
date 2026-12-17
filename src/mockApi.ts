// Browser stand-in for the Rust command layer (test harness only; never active
// under Tauri - see api.ts). Mirrors src-tauri/src/{projects,tasks}.rs
// rules: name/title/description validation, chip_label, append-at-end,
// move-with-renumbering and the status rows seeded like the V7 flow
// migration. State persists in
// localStorage["tp.mock.v1"] so a reload restores the same projects, tasks,
// status rows, column order and settings; `?mockreset` on the URL or
// window.__tpMock.reset() drops it back to the fresh-install empty state, and
// window.__tpMock.addStatus()/removeStatus() insert and remove status rows.
// The module also carries a fake OpenCode service (see the agent section):
// the dispatch command mirrors, the session lifecycle, the event fan-out and
// the scripted transitions window.__tpMock.agent drives.

import type {
  AgentAttentionEventPayload,
  AgentAttentionSnapshotDto,
  AgentConnectionDto,
  AgentEventPayload,
  AgentIntegrationDto,
  AgentStatusDto,
  AttachmentDto,
  BoardDto,
  DatabaseInfoDto,
  McpChangedEvent,
  McpStatusDto,
  ProjectDto,
  ServerStatusDto,
  StatusDto,
  TaskDto,
  TaskMessageDto,
} from "./types";
import { chipLabel, graphemeCount } from "./utils";
import { phaseContract } from "./phaseContracts";
import { renderAgentPrompt } from "./agentPrompt";

const PALETTE_LEN = 16;
const STORAGE_KEY = "tp.mock.v1";
const MAX_ICON_IMAGE_BYTES = 512 * 1024;
const IMAGE_DATA_URL = /^data:image\/(?:png|jpeg|webp|gif|bmp);base64,[A-Za-z0-9+/]+={0,2}$/;

interface ProjectRow {
  id: number;
  name: string;
  colorIndex: number;
  iconImage: string | null;
  workdir: string | null;
  // The rail order: the listing sorts by it, the move renumbers it (design D6).
  position: number;
}

interface TaskRow {
  id: number;
  projectId: number;
  title: string;
  description: string | null;
  status: string;
  position: number;
}

// The task_attachments mirror: the base64 payload rides in state so the
// on-demand read answers with the stored data URL, like the BLOB column.
interface AttachmentRow {
  id: number;
  taskId: number;
  position: number;
  mime: string;
  byteSize: number;
  payload: string;
}

// The status rows seeded like the V7 flow migration: the seven starter
// columns and their language-catalog entries. The harness never defines a set
// of its own; window.__tpMock.addStatus()/removeStatus() edit these rows.
function seedStatuses(): StatusDto[] {
  return [
    { key: "backlog", position: 0, labelKey: "column.backlog" },
    { key: "explore", position: 1, labelKey: "column.explore" },
    { key: "propose", position: 2, labelKey: "column.propose" },
    { key: "apply", position: 3, labelKey: "column.apply" },
    { key: "verify", position: 4, labelKey: "column.verify" },
    { key: "archive", position: 5, labelKey: "column.archive" },
    { key: "done", position: 6, labelKey: "column.done" },
  ];
}

// ---- the fake OpenCode service ----
// Mirrors the backend's agent_dispatch rules against in-memory state instead
// of a real service: the registration presence, the fresh session every
// dispatch opens, the prompt echo and the event fan-out. The scripted part
// (permissions, outcomes, the agent's MCP write-back) is driven through
// window.__tpMock.agent, so every card transition is deterministic.

interface AgentPermissionReq {
  id: string;
  action: string;
  resources: string[];
  message: string | null;
}

interface AgentSessionRow {
  id: string;
  directory: string;
  // The terminal result once the run reached one; null while it has not.
  outcome: string | null;
  running: boolean;
  permissions: AgentPermissionReq[];
}

// The agent_runs mirror: the append-only run log — every dispatch appends a
// row, the task's current session is its most recent run.
interface AgentRunRow {
  taskId: number;
  sessionId: string;
  directory: string;
  // The phase status the run was dispatched from; null for legacy rows and
  // follow-up-created sessions (no automatic continuation).
  dispatchStatus: string | null;
}

interface AgentPromptEcho {
  sessionId: string;
  text: string;
  messageId: string;
}

// The task_messages mirror: one row of a task's chat thread. The shape
// matches TaskMessageDto — the mock stores what the server would store, so
// the listing command is the same read.
interface AgentMessageRow {
  id: string;
  taskId: number;
  sessionId: string | null;
  role: "user" | "agent" | "system";
  kind: "prompt" | "reply" | "question" | "error" | "ask_question" | null;
  text: string;
  // The ask lifecycle: NULL while the question waits for the user's answer,
  // the marking time once delivered; null for every other kind.
  answeredAt: number | null;
  createdAt: number;
}

interface AgentServiceState {
  // The registration file's presence: false mirrors "OpenCode is not
  // running", which the backend reports instead of a service failure.
  serviceRunning: boolean;
  // The scripted connection-test failure code: when set, the test reports
  // it instead of probing the service, so the harness drives every
  // indicator state. Scoped to the connection test only.
  serviceFailure: string | null;
  sessions: AgentSessionRow[];
  runs: AgentRunRow[];
  prompts: AgentPromptEcho[];
  // The chat thread rows: dispatch prompts, follow-ups and scripted agent
  // replies, in insertion order (the listing sorts by time and id).
  messages: AgentMessageRow[];
  nextSessionId: number;
  nextRequestId: number;
  nextMessageId: number;
}

function seedAgentService(): AgentServiceState {
  return {
    serviceRunning: true,
    serviceFailure: null,
    sessions: [],
    runs: [],
    prompts: [],
    messages: [],
    nextSessionId: 1,
    nextRequestId: 1,
    nextMessageId: 1,
  };
}

interface MockState {
  projects: ProjectRow[];
  tasks: TaskRow[];
  attachments: AttachmentRow[];
  statuses: StatusDto[];
  agent: AgentServiceState;
  nextProjectId: number;
  nextTaskId: number;
  nextAttachmentId: number;
  colorCursor: number;
  settings: Record<string, string>;
}

// Runtime-only attention state mirroring the Rust tracker: counts, per-task
// transition observations, suppressed sessions and the view/focus context.
// It is module memory, never part of the persisted localStorage state.
interface AttentionObserved {
  sessionId: string;
  outcome: string | null;
  permissionIds: Set<string>;
  pendingQuestion: boolean;
}

interface AttentionRuntime {
  counts: Record<number, number>;
  observed: Map<number, AttentionObserved>;
  suppressedSessions: Set<string>;
  activeProject: number | null;
  boardVisible: boolean;
  focused: boolean;
}

function buildAttentionBaseline(): Map<number, AttentionObserved> {
  repairStaleAsks();
  const observed = new Map<number, AttentionObserved>();
  const latestRuns = new Map<number, AgentRunRow>();
  for (const run of state.agent.runs) latestRuns.set(run.taskId, run);
  for (const [taskId, run] of latestRuns) {
    const session = state.agent.sessions.find((s) => s.id === run.sessionId);
    const pendingQuestion = state.agent.messages.some(
      (m) => m.taskId === taskId && m.kind === "ask_question" && m.answeredAt === null,
    );
    observed.set(taskId, {
      sessionId: run.sessionId,
      outcome: session?.outcome ?? null,
      permissionIds: new Set(session?.permissions.map((p) => p.id) ?? []),
      pendingQuestion,
    });
  }
  return observed;
}

function createAttentionRuntime(): AttentionRuntime {
  return {
    counts: {},
    observed: buildAttentionBaseline(),
    suppressedSessions: new Set(),
    activeProject: null,
    boardVisible: false,
    focused: true,
  };
}

function emptyState(): MockState {
  return {
    projects: [],
    tasks: [],
    attachments: [],
    statuses: seedStatuses(),
    agent: seedAgentService(),
    nextProjectId: 1,
    nextTaskId: 1,
    nextAttachmentId: 1,
    colorCursor: 0,
    // Clamp preferences mirror the backend defaults (enabled, 4 lines); the
    // generic get/set_setting pair serves them like any other key.
    settings: { "board.clamp.enabled": "1", "board.clamp.lines": "4" },
  };
}

// Hydrate once from storage; `?mockreset` discards the stored entry first.
function hydrate(): MockState {
  if (new URLSearchParams(window.location.search).has("mockreset")) {
    localStorage.removeItem(STORAGE_KEY);
    return emptyState();
  }
  const raw = localStorage.getItem(STORAGE_KEY);
  if (raw !== null) {
    try {
      const parsed = JSON.parse(raw) as MockState;
      // Harness state written before the status rows existed: seed them like
      // the migration does instead of breaking the board.
      if (!Array.isArray(parsed.statuses)) parsed.statuses = seedStatuses();
      // Harness state written before the attachment table existed: start it
      // empty instead of breaking the attachment commands.
      if (!Array.isArray(parsed.attachments)) parsed.attachments = [];
      if (!Number.isInteger(parsed.nextAttachmentId)) parsed.nextAttachmentId = 1;
      // Harness state written before the fake service existed: seed it like
      // the migration does, so a reload never breaks the agent commands.
      if (!parsed.agent || !Array.isArray(parsed.agent.sessions)) {
        parsed.agent = seedAgentService();
      }
      // Harness state written before the scripted failure existed: default
      // it to no scripting, like a fresh install.
      if (parsed.agent.serviceFailure === undefined) {
        parsed.agent.serviceFailure = null;
      }
      // Harness state written before the thread rows existed: start them
      // empty, like a task that was never dispatched.
      if (!Array.isArray(parsed.agent.messages)) {
        parsed.agent.messages = [];
      }
      // Harness state written before the dispatch origin existed: legacy
      // runs normalize to null, so they never auto-continue.
      if (Array.isArray(parsed.agent.runs)) {
        for (const run of parsed.agent.runs) {
          const row = run as AgentRunRow & { dispatchStatus?: string | null };
          if (row.dispatchStatus === undefined) row.dispatchStatus = null;
        }
      }
      // Harness state written before the project position existed: backfill
      // it from the array index — the stored order is the insertion order —
      // like the migration backfills the id order.
      if (Array.isArray(parsed.projects)) {
        parsed.projects.forEach((p, i) => {
          if (!Number.isInteger(p.position)) p.position = i;
        });
      }
      return parsed;
    } catch {
      // A corrupt entry is treated like no stored state.
    }
  }
  return emptyState();
}

let state: MockState = hydrate();
let attention: AttentionRuntime = createAttentionRuntime();
let lastTaskbarBadge: { count: number; description: string } | null = null;
// Runtime-only automatic-continuation deduplication: session ids whose live
// successful completion was already consumed. Cleared by reset(), never
// persisted — loaded state and status pushes never trigger continuation.
const autoFollowConsumed = new Set<string>();

// Rewrite the storage entry after every mutation. A very large harness image
// set can exceed the localStorage quota: the in-memory state stays the truth
// for the session, and the next smaller mutation rewrites the entry.
function persist(): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state));
  } catch {
    // Quota exceeded: persistence degrades to session-only.
  }
}

// Discard the stored state and return to the fresh-install state in memory.
function reset(): void {
  localStorage.removeItem(STORAGE_KEY);
  state = emptyState();
  attention = createAttentionRuntime();
  autoFollowConsumed.clear();
  lastTaskbarBadge = null;
  serviceActionLog = [];
  openedUrlLog = [];
  failNextUpdateFlag = false;
  failNextSendFlag = false;
}

declare global {
  interface Window {
    __tpMock?: {
      reset(): void;
      addStatus(key: string, labelKey?: string): StatusDto;
      removeStatus(key: string): void;
      // Simulates the server outage so the server-unavailable state can be
      // exercised; the event goes out like the backend's `server:state`.
      setServerAvailable(available: boolean): void;
      // Scripts the deployment mode (the Server group's mode text and its
      // mode action) and the server-reported version (the update-required
      // state against the client mirror); both emit like `server:state`.
      setServerMode(mode: "portable" | "service"): void;
      setServerVersion(version: string | null): void;
      // The recorded service actions (install/uninstall/update) — the
      // confirmation-flow assertions; cleared by reset().
      serviceActions(): string[];
      // The recorded opener handoffs (the Markdown renderer's link
      // activations) — cleared by reset().
      openedUrls(): string[];
      // Scripts the next updateTask rejection (the refused-save path).
      failNextUpdate(): void;
      agent: {
        // The registration presence: false makes the agent commands report
        // "OpenCode is not running", like the backend without a registration.
        setServiceRunning(running: boolean): void;
        // Scripts the connection-test failure: the next test reports the
        // code instead of probing the service; null restores the real
        // presence-based outcome. Scoped to the connection test only.
        setServiceFailure(code: string | null): void;
        // Raises a permission request on the mapped session mid-run.
        raisePermission(
          taskId: number,
          request: { action: string; resources: string[]; message?: string | null },
        ): AgentPermissionReq;
        // Scripts an agent reply: the text lands in the task's thread as an
        // agent message, like a finished assistant turn, and the event the
        // real service emits for a new message part follows it.
        replyTo(taskId: number, text: string): void;
        // Scripts the next follow-up send as undeliverable: it fails with the
        // service's refusal and the thread stays unchanged.
        failNextSend(): void;
        // Ends the run with the scripted terminal outcome.
        finishRun(taskId: number, outcome: "succeeded" | "failed"): void;
        // Removes the session from the service; the run stays, so the
        // next resolve reports the gone session as the row's error.
        dropSession(taskId: number): void;
        // The agent's MCP write-back: a scripted move through the mirrored
        // status rows, with the same invalidation a real mutation triggers.
        moveTaskAsAgent(taskId: number, status: string): TaskDto;
        // The agent's ask write-back: the `agent_ask` MCP call's pending
        // question row plus the change notification, so the card flips to
        // waiting-for-answer and the thread carries the question.
        ask(taskId: number, question: string): TaskMessageDto;
        // Scripts the main window focus (default focused) so the focus-aware
        // attention clearing and unfocused accumulation can be walked.
        setWindowFocused(focused: boolean): void;
        // The runtime attention snapshot and the last taskbar-badge handoff
        // recorded by the mock for harness assertions.
        attentionState(): AgentAttentionSnapshotDto;
        taskbarBadge(): { count: number; description: string } | null;
        // A snapshot of the fake service for assertions.
        state(): AgentServiceState;
      };
    };
  }
}
window.__tpMock = {
  reset,
  addStatus,
  removeStatus,
  setServerAvailable,
  setServerMode,
  setServerVersion,
  serviceActions,
  openedUrls,
  failNextUpdate,
  agent: {
    setServiceRunning,
    setServiceFailure,
    raisePermission,
    replyTo,
    failNextSend,
    finishRun,
    dropSession,
    moveTaskAsAgent,
    ask,
    setWindowFocused,
    attentionState: agentAttentionState,
    taskbarBadge: () => (lastTaskbarBadge ? { ...lastTaskbarBadge } : null),
    state: agentStateSnapshot,
  },
};

// The event channels the real backend emits: `agent-event` (stream frames of
// mapped sessions and resolved status pushes) and `mcp:changed`
// (agent-driven mutations). The browser harness subscribes through the same
// wrappers api.ts uses, so a scripted transition invalidates the UI exactly
// like the real pipeline does.
// Listeners are stored as unique wrapper objects, not bare handlers: React
// StrictMode mounts, unmounts and remounts with the same stable callback,
// and a Set keyed by the handler would deduplicate the second subscription
// onto the first one's entry — then the first mount's late cleanup (the
// subscribe promise resolves after the effect cycle) would delete the entry
// the surviving subscription still needs. A per-call entry keeps each
// subscription independent.
const agentListeners = new Set<{ handler: (payload: AgentEventPayload) => void }>();
const attentionListeners = new Set<{
  handler: (payload: AgentAttentionEventPayload) => void;
}>();
const mcpListeners = new Set<{ handler: (event: McpChangedEvent) => void }>();

export function onAgentEvent(handler: (payload: AgentEventPayload) => void): () => void {
  const entry = { handler };
  agentListeners.add(entry);
  return () => {
    agentListeners.delete(entry);
  };
}

export function onAgentAttention(
  handler: (payload: AgentAttentionEventPayload) => void,
): () => void {
  const entry = { handler };
  attentionListeners.add(entry);
  return () => {
    attentionListeners.delete(entry);
  };
}

function attentionSnapshot(): AgentAttentionSnapshotDto {
  const counts: Record<string, number> = {};
  let total = 0;
  for (const [projectId, count] of Object.entries(attention.counts)) {
    if (count > 0) {
      counts[projectId] = count;
      total += count;
    }
  }
  return { counts, total };
}

function emitAttention(chime: boolean): void {
  const payload: AgentAttentionEventPayload = { ...attentionSnapshot(), chime };
  for (const entry of [...attentionListeners]) entry.handler(payload);
}

export function onMcpChanged(handler: (event: McpChangedEvent) => void): () => void {
  const entry = { handler };
  mcpListeners.add(entry);
  return () => {
    mcpListeners.delete(entry);
  };
}

function emitAgentEvent(payload: AgentEventPayload): void {
  for (const entry of [...agentListeners]) entry.handler(payload);
}

function emitMcpChanged(event: McpChangedEvent): void {
  for (const entry of [...mcpListeners]) entry.handler(event);
}

// ---- runtime attention transition logic (mirror of the Rust tracker) ----

function attentionRecording(): boolean {
  return agentIntegrationStatus().enabled;
}

function attentionObservedFor(taskId: number, sessionId: string): AttentionObserved {
  let observed = attention.observed.get(taskId);
  if (!observed || observed.sessionId !== sessionId) {
    const pendingQuestion = observed?.pendingQuestion ?? false;
    observed = {
      sessionId,
      outcome: null,
      permissionIds: new Set(),
      pendingQuestion,
    };
    attention.observed.set(taskId, observed);
  }
  return observed;
}

function attentionTakeCount(projectId: number): boolean {
  const count = attention.counts[projectId] ?? 0;
  if (count <= 0) return false;
  delete attention.counts[projectId];
  return true;
}

function attentionQualify(projectId: number): void {
  const seenImmediately =
    attention.focused && attention.boardVisible && attention.activeProject === projectId;
  if (!seenImmediately) {
    attention.counts[projectId] = (attention.counts[projectId] ?? 0) + 1;
  }
  emitAttention(true);
}

function attentionStarted(taskId: number, sessionId: string): void {
  if (!attentionRecording()) return;
  const observed = attentionObservedFor(taskId, sessionId);
  observed.outcome = null;
  observed.permissionIds.clear();
}

function attentionTerminal(
  taskId: number,
  projectId: number,
  sessionId: string,
  outcome: "succeeded" | "failed" | "interrupted",
): void {
  if (!attentionRecording()) return;
  const observed = attentionObservedFor(taskId, sessionId);
  if (observed.outcome === outcome) return;
  observed.outcome = outcome;
  if (outcome === "interrupted" && attention.suppressedSessions.delete(sessionId)) {
    return;
  }
  attentionQualify(projectId);
}

function attentionPermissionAsked(
  taskId: number,
  projectId: number,
  sessionId: string,
  requestId: string,
): void {
  if (!attentionRecording()) return;
  const observed = attentionObservedFor(taskId, sessionId);
  const wasEmpty = observed.permissionIds.size === 0;
  observed.permissionIds.add(requestId);
  if (wasEmpty) attentionQualify(projectId);
}

function attentionPermissionReplied(taskId: number, sessionId: string, requestId: string): void {
  if (!attentionRecording()) return;
  const observed = attention.observed.get(taskId);
  if (observed && observed.sessionId === sessionId) {
    observed.permissionIds.delete(requestId);
  }
}

function attentionSuppressSession(sessionId: string): void {
  attention.suppressedSessions.add(sessionId);
}

function attentionAskPending(taskId: number): void {
  if (!attentionRecording()) return;
  const run = latestRun(taskId);
  if (!run) return;
  const task = state.tasks.find((t) => t.id === taskId);
  if (!task) return;
  const observed = attentionObservedFor(taskId, run.sessionId);
  if (observed.pendingQuestion) return;
  observed.pendingQuestion = true;
  attentionQualify(task.projectId);
}

function attentionQuestionAnswered(taskId: number): void {
  const observed = attention.observed.get(taskId);
  if (observed) observed.pendingQuestion = false;
}

export function agentAttentionState(): AgentAttentionSnapshotDto {
  return attentionSnapshot();
}

export function agentAttentionSetView(
  activeProjectId: number | null,
  boardVisible: boolean,
): void {
  attention.activeProject = activeProjectId;
  attention.boardVisible = boardVisible;
  if (attention.focused && boardVisible && activeProjectId !== null) {
    if (attentionTakeCount(activeProjectId)) emitAttention(false);
  }
}

export function agentAttentionReset(): void {
  attention.counts = {};
  attention.suppressedSessions = new Set();
  attention.observed = buildAttentionBaseline();
  emitAttention(false);
}

export function agentAttentionSetTaskbarBadge(count: number, description: string): void {
  lastTaskbarBadge = { count, description };
}

function setWindowFocused(focused: boolean): void {
  attention.focused = focused;
  if (focused && attention.activeProject !== null) {
    if (attentionTakeCount(attention.activeProject)) emitAttention(false);
  }
}

// Port of projects.rs::validate_name.
function validateName(raw: string): string {
  const trimmed = raw.trim();
  if (graphemeCount(trimmed) < 2) {
    throw new Error("project name needs at least two characters");
  }
  return trimmed;
}

// Port of projects.rs::validate_image_data_url: MIME prefix, base64 shape and
// the decoded 512 KiB cap.
function validateImageDataUrl(value: string): void {
  if (!IMAGE_DATA_URL.test(value)) {
    throw new Error("image must be a supported base64 data URL");
  }
  const payload = value.slice(value.indexOf(",") + 1);
  const padding = payload.endsWith("==") ? 2 : payload.endsWith("=") ? 1 : 0;
  if (payload.length % 4 !== 0) {
    throw new Error("image payload is not valid base64");
  }
  const decodedLength = (payload.length / 4) * 3 - padding;
  if (decodedLength > MAX_ICON_IMAGE_BYTES) {
    throw new Error("image is larger than 512 KiB");
  }
}

// Port of tasks.rs::validate_title.
function validateTitle(title: string): string {
  const trimmed = title.trim();
  if (trimmed === "") {
    throw new Error("task title must not be empty");
  }
  return trimmed;
}

// Port of tasks.rs::validate_description.
function validateDescription(description: string): string {
  const trimmed = description.trim();
  if (trimmed === "") {
    throw new Error("task description must not be empty");
  }
  return trimmed;
}

function validateStatus(status: string): void {
  if (!state.statuses.some((s) => s.key === status)) {
    throw new Error(`unknown status ${JSON.stringify(status)}`);
  }
}

// Mirrors tasks.rs::list_statuses: position, then key.
function orderedStatuses(): StatusDto[] {
  return [...state.statuses].toSorted(
    (a, b) => a.position - b.position || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0),
  );
}

// Harness hooks for the status rows (see the module header): the browser
// scenarios insert an extra status and remove it again, which no screen does.
// A row tasks still reference stays, mirroring the foreign key.
export function addStatus(key: string, labelKey?: string): StatusDto {
  const trimmed = key.trim();
  if (trimmed === "") {
    throw new Error("status key must not be empty");
  }
  if (state.statuses.some((s) => s.key === trimmed)) {
    throw new Error(`status ${JSON.stringify(trimmed)} already exists`);
  }
  const status: StatusDto = {
    key: trimmed,
    position: state.statuses.reduce((max, s) => Math.max(max, s.position), -1) + 1,
    labelKey: labelKey ?? `column.${trimmed}`,
  };
  state.statuses.push(status);
  persist();
  return { ...status };
}

export function removeStatus(key: string): void {
  if (!state.statuses.some((s) => s.key === key)) {
    throw new Error(`status ${JSON.stringify(key)} not found`);
  }
  if (state.tasks.some((t) => t.status === key)) {
    throw new Error("FOREIGN KEY constraint failed");
  }
  state.statuses = state.statuses.filter((s) => s.key !== key);
  persist();
}

function projectRow(p: ProjectRow): ProjectDto {
  return {
    id: p.id,
    name: p.name,
    label: chipLabel(p.name),
    colorIndex: p.colorIndex,
    iconImage: p.iconImage ?? null,
    workdir: p.workdir ?? null,
  };
}

function taskRowCopy(t: TaskRow): TaskDto {
  return structuredClone(t);
}

function orderedColumn(projectId: number, status: string): TaskRow[] {
  return state.tasks
    .filter((t) => t.projectId === projectId && t.status === status)
    .toSorted((a, b) => a.position - b.position || a.id - b.id);
}

function renumber(column: TaskRow[]): void {
  column.forEach((t, i) => {
    t.position = i;
  });
}

// Mirrors projects.rs::list_projects: position, then id.
export function listProjects(): ProjectDto[] {
  return [...state.projects]
    .toSorted((a, b) => a.position - b.position || a.id - b.id)
    .map(projectRow);
}

export function addProject(name: string): ProjectDto {
  const trimmed = validateName(name);
  // Divergence from the backend's random palette pick: the harness assigns
  // colors round-robin from the persisted cursor so screenshots stay
  // reproducible across reloads.
  const position = state.projects.reduce((max, p) => Math.max(max, p.position), -1) + 1;
  const project = { id: state.nextProjectId++, name: trimmed, colorIndex: state.colorCursor++ % PALETTE_LEN, iconImage: null, workdir: null, position };
  state.projects.push(project);
  persist();
  return projectRow(project);
}

export function updateProject(
  id: number,
  name: string,
  colorIndex: number,
  iconImage: string | null,
  workdir: string | null,
): ProjectDto {
  const trimmed = validateName(name);
  if (!Number.isInteger(colorIndex) || colorIndex < 0 || colorIndex >= PALETTE_LEN) {
    throw new Error(`palette entry ${colorIndex} is out of range`);
  }
  if (iconImage !== null) validateImageDataUrl(iconImage);
  const project = state.projects.find((p) => p.id === id);
  if (!project) throw new Error(`project ${id} not found`);
  project.name = trimmed;
  project.colorIndex = colorIndex;
  project.iconImage = iconImage;
  // Port of the backend's rule: null clears, a blank string clears, anything
  // else stores trimmed. The path itself is validated at dispatch, not here.
  const dir = workdir?.trim() ?? "";
  project.workdir = dir === "" ? null : dir;
  persist();
  return projectRow(project);
}

export function deleteProject(id: number): void {
  const taskIds = state.tasks.filter((t) => t.projectId === id).map((t) => t.id);
  // Mirrors the FK ON DELETE CASCADE: tasks of the project go with it, and
  // with them their images and agent run records. The sessions stay in the
  // service, like the real OpenCode history.
  state.projects = state.projects.filter((p) => p.id !== id);
  state.tasks = state.tasks.filter((t) => t.projectId !== id);
  state.attachments = state.attachments.filter((a) => !taskIds.includes(a.taskId));
  state.agent.runs = state.agent.runs.filter((r) => !taskIds.includes(r.taskId));
  persist();
  const hadAttention = (attention.counts[id] ?? 0) > 0;
  delete attention.counts[id];
  for (const taskId of taskIds) attention.observed.delete(taskId);
  if (hadAttention) emitAttention(false);
}

// Port of projects.rs::move_project: drop the project from the ordering,
// re-insert it at the clamped index excluding itself, renumber 0..n.
export function moveProject(projectId: number, targetIndex: number): ProjectDto {
  const project = state.projects.find((p) => p.id === projectId);
  if (!project) throw new Error(`project ${projectId} not found`);
  const ordered = state.projects
    .filter((p) => p.id !== projectId)
    .toSorted((a, b) => a.position - b.position || a.id - b.id);
  const index = Math.max(0, Math.min(targetIndex, ordered.length));
  ordered.splice(index, 0, project);
  ordered.forEach((p, i) => {
    p.position = i;
  });
  persist();
  return projectRow(project);
}

// The browser harness reads no local files; the picker uses a file input and
// the same downscale helper instead (see api.ts).
export function readProjectImage(_path: string): string {
  throw new Error("reading local files is not available in the browser harness");
}

export function addTask(
  projectId: number,
  status: string,
  title: string,
  description: string,
  images: string[] = [],
): TaskDto {
  validateStatus(status);
  const trimmed = validateTitle(title);
  const desc = validateDescription(description);
  // A new task starts empty: the cap applies to the batch alone, and the
  // validation runs before the task exists, so a rejected image creates no
  // task and stores no image (the all-or-nothing rule).
  const validated = validateAttachmentBatch(images, 0);
  const column = orderedColumn(projectId, status);
  const position = column.length === 0 ? 0 : column.at(-1)!.position + 1;
  const task: TaskRow = {
    id: state.nextTaskId++,
    projectId,
    title: trimmed,
    description: desc,
    status,
    position,
  };
  state.tasks.push(task);
  validated.forEach((item, offset) => {
    state.attachments.push({
      id: state.nextAttachmentId++,
      taskId: task.id,
      position: offset,
      mime: item.mime,
      byteSize: item.byteSize,
      payload: item.payload,
    });
  });
  persist();
  return taskRowCopy(task);
}

// Port of attachments.rs: the limits and the rules, so the harness rejects
// exactly what the server rejects — same caps, same allowlist, same error
// text with the 1-based element position.
const MAX_ATTACHMENTS_PER_TASK = 10;
const MAX_ATTACHMENT_BYTES = 1024 * 1024;

// Port of the attachment-narrowed sniff: png/jpeg/webp by magic bytes, the
// declared MIME never decides.
function sniffAttachmentMime(bytes: Uint8Array): string | null {
  if (
    bytes.length >= 8 &&
    bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47 &&
    bytes[4] === 0x0d && bytes[5] === 0x0a && bytes[6] === 0x1a && bytes[7] === 0x0a
  ) {
    return "image/png";
  }
  if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) {
    return "image/jpeg";
  }
  const tag = (offset: number, text: string) =>
    [...text].every((ch, i) => bytes[offset + i] === ch.charCodeAt(0));
  if (bytes.length >= 12 && tag(0, "RIFF") && tag(8, "WEBP")) {
    return "image/webp";
  }
  return null;
}

interface ValidatedAttachment {
  mime: string;
  payload: string;
  byteSize: number;
}

// Port of attachments.rs::validate_attachment: the data-URL shape, the
// decoded-size cap and the content allowlist. The error text names the rule
// the element broke, without the request position (the caller names it).
function validateAttachment(value: string): ValidatedAttachment {
  const comma = value.indexOf(",");
  const header = comma === -1 ? "" : value.slice(0, comma);
  if (comma === -1) throw new Error("must be a data URL");
  if (!header.startsWith("data:") || !header.endsWith(";base64")) {
    throw new Error("must be a base64 data URL");
  }
  const payload = value.slice(comma + 1);
  if (
    payload.length === 0 ||
    payload.length % 4 !== 0 ||
    !/^[A-Za-z0-9+/]*={0,2}$/.test(payload)
  ) {
    throw new Error("is not valid base64");
  }
  const padding = payload.endsWith("==") ? 2 : payload.endsWith("=") ? 1 : 0;
  if ((payload.length / 4) * 3 - padding > MAX_ATTACHMENT_BYTES) {
    throw new Error("is larger than 1 MiB");
  }
  let binary: string;
  try {
    binary = atob(payload);
  } catch {
    throw new Error("is not valid base64");
  }
  const bytes = Uint8Array.from(binary, (ch) => ch.charCodeAt(0));
  const mime = sniffAttachmentMime(bytes);
  if (mime === null) throw new Error("is not a supported image");
  return { mime, payload, byteSize: bytes.length };
}

// Port of attachments.rs::validate_batch: every element first — the first
// offending element names its 1-based position in the request — then the
// count against the images the task already holds.
function validateAttachmentBatch(images: string[], existing: number): ValidatedAttachment[] {
  const validated = images.map((image, index) => {
    try {
      return validateAttachment(image);
    } catch (error) {
      throw new Error(`image ${index + 1} ${error instanceof Error ? error.message : String(error)}`);
    }
  });
  if (existing + validated.length > MAX_ATTACHMENTS_PER_TASK) {
    throw new Error(`a task holds at most ${MAX_ATTACHMENTS_PER_TASK} images`);
  }
  return validated;
}

function attachmentRowCopy(a: AttachmentRow): AttachmentDto {
  return {
    id: a.id,
    taskId: a.taskId,
    mime: a.mime,
    byteSize: a.byteSize,
    position: a.position,
    width: null,
    height: null,
  };
}

// Mirrors attachments.rs::list_for_task: metadata only, never the bytes.
export function listTaskAttachments(taskId: number): AttachmentDto[] {
  return state.attachments
    .filter((a) => a.taskId === taskId)
    .toSorted((a, b) => a.position - b.position || a.id - b.id)
    .map(attachmentRowCopy);
}

// Mirrors attachments.rs::get: the read names both the task and the image;
// an image of another task is not found.
export function getTaskAttachment(taskId: number, attachmentId: number): string {
  const attachment = state.attachments.find(
    (a) => a.taskId === taskId && a.id === attachmentId,
  );
  if (!attachment) throw new Error(`attachment ${attachmentId} not found`);
  return `data:${attachment.mime};base64,${attachment.payload}`;
}

// Mirrors attachments.rs::add_many: validate the whole batch first — the
// count against the task's current images included — and only then store.
export function addTaskAttachments(taskId: number, images: string[]): AttachmentDto[] {
  const task = state.tasks.find((t) => t.id === taskId);
  if (!task) throw new Error(`task ${taskId} not found`);
  const existing = state.attachments.filter((a) => a.taskId === taskId).length;
  const validated = validateAttachmentBatch(images, existing);
  const added = validated.map((item, offset) => {
    const row: AttachmentRow = {
      id: state.nextAttachmentId++,
      taskId,
      position: existing + offset,
      mime: item.mime,
      byteSize: item.byteSize,
      payload: item.payload,
    };
    state.attachments.push(row);
    return attachmentRowCopy(row);
  });
  persist();
  return added;
}

// Mirrors attachments.rs::delete: only that image goes, and the order gap
// closes — the remaining images renumber without one.
export function deleteTaskAttachment(taskId: number, attachmentId: number): void {
  const attachment = state.attachments.find(
    (a) => a.taskId === taskId && a.id === attachmentId,
  );
  if (!attachment) throw new Error(`attachment ${attachmentId} not found`);
  const removed = attachment.position;
  state.attachments = state.attachments.filter((a) => a.id !== attachmentId);
  state.attachments
    .filter((a) => a.taskId === taskId && a.position > removed)
    .forEach((a) => {
      a.position -= 1;
    });
  persist();
}

// Scripts a one-shot updateTask rejection so the view card's refused-save
// path (block stays open, text intact, reason shown) is exercisable; the
// flag is consumed by the next call. Cleared by reset().
let failNextUpdateFlag = false;

export function failNextUpdate(): void {
  failNextUpdateFlag = true;
}

export function updateTask(id: number, title: string, description: string): TaskDto {
  if (failNextUpdateFlag) {
    failNextUpdateFlag = false;
    throw new Error("scripted update rejection");
  }
  const trimmed = validateTitle(title);
  const desc = validateDescription(description);
  const task = state.tasks.find((t) => t.id === id);
  if (!task) throw new Error(`task ${id} not found`);
  task.title = trimmed;
  task.description = desc;
  persist();
  return taskRowCopy(task);
}

export function deleteTask(id: number): void {
  state.tasks = state.tasks.filter((t) => t.id !== id);
  // The images and the run records cascade with the task; the session stays
  // in the service.
  state.attachments = state.attachments.filter((a) => a.taskId !== id);
  state.agent.runs = state.agent.runs.filter((r) => r.taskId !== id);
  persist();
  attention.observed.delete(id);
}

export function getBoard(projectId: number): BoardDto {
  return {
    columns: orderedStatuses().map((status) => ({
      status: status.key,
      labelKey: status.labelKey,
      tasks: orderedColumn(projectId, status.key).map(taskRowCopy),
    })),
  };
}

// Port of tasks.rs::move_task: drop the task from its source column (when the
// status changes), then re-insert into the target column at the clamped index
// excluding itself, renumbering the affected columns 0..n.
export function moveTask(taskId: number, targetStatus: string, targetIndex: number): TaskDto {
  validateStatus(targetStatus);
  const task = state.tasks.find((t) => t.id === taskId);
  if (!task) throw new Error(`task ${taskId} not found`);

  if (task.status !== targetStatus) {
    const source = orderedColumn(task.projectId, task.status).filter((t) => t.id !== taskId);
    renumber(source);
  }
  const target = orderedColumn(task.projectId, targetStatus).filter((t) => t.id !== taskId);
  const index = Math.max(0, Math.min(targetIndex, target.length));
  // Insert at `index` in the id list, then renumber by mutating order.
  const before = target.slice(0, index);
  const after = target.slice(index);
  task.status = targetStatus;
  before.forEach((t, i) => {
    t.position = i;
  });
  task.position = index;
  after.forEach((t, i) => {
    t.position = index + 1 + i;
  });
  persist();
  return taskRowCopy(task);
}

export function getSetting(key: string): string | null {
  return state.settings[key] ?? null;
}

export function setSetting(key: string, value: string): void {
  state.settings[key] = value;
  persist();
}

// Simulated database file: the harness never touches real files. The path lives
// in settings so it survives reloads like the real bootstrap config.
const DB_PATH_KEY = "database_path";
const DEFAULT_DB_PATH = "C:\\JustPlan\\data\\planner.db";

function parentDirectory(path: string): string {
  const index = Math.max(path.lastIndexOf("\\"), path.lastIndexOf("/"));
  return index > 0 ? path.slice(0, index) : path;
}

export function getDatabaseInfo(): DatabaseInfoDto {
  const path = state.settings[DB_PATH_KEY] ?? DEFAULT_DB_PATH;
  return { directory: parentDirectory(path), path };
}

export function pickDirectory(): string | null {
  const next = window.prompt("Simulated working directory");
  const trimmed = next?.trim() ?? "";
  return trimmed === "" ? null : trimmed;
}

// MCP status mirror (composed client-side since the server took over the
// endpoint): the harness has one fixed port, `running` tracks the scripted
// server availability, and the error mirrors the outage reason — the same
// shape the backend composes from the config and the liveness probe.
const DEFAULT_MCP_PORT = 47821;

export function mcpStatus(): McpStatusDto {
  return {
    port: DEFAULT_MCP_PORT,
    running: serverStatusState.connected,
    endpoint: `http://127.0.0.1:${DEFAULT_MCP_PORT}/mcp`,
    error: serverStatusState.connected ? null : serverStatusState.reason,
  };
}

// Server connection mirror: the harness's server is "connected" by default,
// and window.__tpMock scripts the states the settings Server group renders:
// setServerAvailable(false) for the outage, setServerMode("service") for the
// service deployment and setServerVersion(...) for the version mismatch that
// triggers the update-required state. The event goes out through the same
// wrapper api.ts uses.
const serverListeners = new Set<{ handler: (status: ServerStatusDto) => void }>();
const serverStatusState: ServerStatusDto = {
  mode: "portable",
  connected: true,
  version: "mock",
  reason: null,
};

// The client-version mirror: the harness has one fixed version, equal to the
// mock server's by default so the update-required state stays off until
// setServerVersion scripts a mismatch.
export function clientVersion(): string {
  return "mock";
}

function emitServerState(): void {
  const snapshot = serverStatus();
  for (const entry of [...serverListeners]) entry.handler(snapshot);
}

export function serverStatus(): ServerStatusDto {
  return { ...serverStatusState };
}

export function onServerState(handler: (status: ServerStatusDto) => void): () => void {
  const entry = { handler };
  serverListeners.add(entry);
  return () => {
    serverListeners.delete(entry);
  };
}

export function setServerAvailable(available: boolean): void {
  serverStatusState.connected = available;
  serverStatusState.reason = available ? null : "simulated outage (browser harness)";
  emitServerState();
}

export function setServerMode(mode: "portable" | "service"): void {
  serverStatusState.mode = mode;
  emitServerState();
}

export function setServerVersion(version: string | null): void {
  serverStatusState.version = version;
  emitServerState();
}

export function startService(): void {
  // The browser harness has no service manager; the action is inert here
  // and the real SCM answer travels back from the backend under Tauri.
}

// The Server group's service actions: the harness has no service manager
// and no installer, so a confirmed action is recorded instead of performed
// — the confirmation gate is what the UI test asserts. The real elevated
// flows come with the installer (6.2–6.4) and the upgrade tasks (7.1–7.2).
let serviceActionLog: string[] = [];

export function installService(): void {
  serviceActionLog.push("install");
}

export function uninstallService(returnData: boolean): void {
  serviceActionLog.push(returnData ? "uninstall:return-data" : "uninstall:keep-data");
}

export function updateServer(): void {
  serviceActionLog.push("update");
}

export function serviceActions(): string[] {
  return [...serviceActionLog];
}

// The opener handoffs: the Markdown renderer's links reach the opener plugin
// under Tauri; in the browser harness there is no plugin, so every URL the
// renderer would hand over is recorded instead — the link-activation
// assertions read it. Cleared by reset().
let openedUrlLog: string[] = [];

export function recordOpenedUrl(url: string): void {
  openedUrlLog.push(url);
}

export function openedUrls(): string[] {
  return [...openedUrlLog];
}

// Agent integration settings mirror (ports the backend's settings rules):
// the enabled flag defaults to off, the provider to OpenCode; the choice
// lives in the same settings map, so it persists with the rest and belongs
// to the mock's single database.
const INTEGRATION_ENABLED_KEY = "agent_integration_enabled";
const PROVIDER_KEY = "agent_provider";
const DEFAULT_PROVIDER = "opencode";

export function agentIntegrationStatus(): AgentIntegrationDto {
  return {
    enabled: state.settings[INTEGRATION_ENABLED_KEY] === "1",
    provider: state.settings[PROVIDER_KEY] || DEFAULT_PROVIDER,
  };
}

export function agentSetIntegrationEnabled(enabled: boolean): AgentIntegrationDto {
  state.settings[INTEGRATION_ENABLED_KEY] = enabled ? "1" : "0";
  persist();
  if (enabled) {
    // Turning on baselines silently from the persisted fake state: finished
    // runs already on record never notify on enable.
    attention.observed = buildAttentionBaseline();
    attention.suppressedSessions = new Set();
  } else {
    attention.counts = {};
    attention.observed = new Map();
    attention.suppressedSessions = new Set();
    emitAttention(false);
  }
  return agentIntegrationStatus();
}

export function agentSetProvider(provider: string): AgentIntegrationDto {
  // Mirror of the backend's set_provider validation: only the implemented
  // providers store; an unimplemented value is refused with the same message
  // and the stored selection remains.
  if (provider !== DEFAULT_PROVIDER) {
    throw new Error(`the agent provider ${provider} is not implemented`);
  }
  state.settings[PROVIDER_KEY] = provider;
  persist();
  return agentIntegrationStatus();
}

// Port of the connection test against the fake service: a scripted failure
// code takes precedence, then the registration presence decides — down
// mirrors "not running", up reports the version the fake service publishes.
// The small delay mirrors the real command's IPC+HTTP round trip, so the
// busy state is observable in the harness.
export async function agentTestConnection(): Promise<AgentConnectionDto> {
  await new Promise((resolve) => setTimeout(resolve, 40));
  const failure = state.agent.serviceFailure;
  if (failure !== null) {
    return { ok: false, version: null, reason: failure };
  }
  if (!state.agent.serviceRunning) {
    return { ok: false, version: null, reason: "not-running" };
  }
  return { ok: true, version: "2.5.0", reason: null };
}

// ---- the fake service's command mirrors and scripted transitions ----

// The gate the real backend applies FIRST to the four agent commands: off
// refuses with the exact backend message. The settings reads and the
// connection test stay ungated — testing is how the integration gets turned
// on. The frontend skips its status fetch when off, so the gate is the
// mirror that keeps a direct call honest, not a path the UI relies on.
const INTEGRATION_DISABLED = "agent integration is disabled";

function requireIntegrationEnabled(): void {
  if (!agentIntegrationStatus().enabled) {
    throw new Error(INTEGRATION_DISABLED);
  }
}

// Port of agent_dispatch::describe for the unavailable service: the message
// names starting OpenCode as the fix.
const SERVICE_DOWN = "OpenCode is not running: start OpenCode and try again";

function requireService(): void {
  if (!state.agent.serviceRunning) throw new Error(SERVICE_DOWN);
}

// The per-task single-flight guard, mirroring the backend's registry: the
// mock's dispatch holds the flight across its short simulated round trip, so
// an overlapping activation is rejected just like the backend's.
const dispatchInFlight = new Set<number>();
const IN_FLIGHT_ERROR = "a dispatch for this task is already in progress";

// The fixed forward phase map: each phase status resolves the next status a
// successful run continues into. `archive -> done` resolves a status without
// a contract, so it dispatches nothing.
const FORWARD_TARGETS: Record<string, string> = {
  explore: "propose",
  propose: "apply",
  apply: "verify",
  verify: "archive",
  archive: "done",
};

// The task's current run: the most recent run record (insertion order),
// mirroring the backend's most-recent-run resolution.
function latestRun(taskId: number): AgentRunRow | undefined {
  for (let i = state.agent.runs.length - 1; i >= 0; i--) {
    if (state.agent.runs[i].taskId === taskId) return state.agent.runs[i];
  }
  return undefined;
}

// Port of agent_dispatch::dispatch: the status gate, the workdir rule, the
// fresh session every execute opens, the run record appended before the
// prompt and the prompt echo under a fresh idempotency id. The browser has
// no filesystem, so the path-existence check stays the backend's; the
// set/unset rule is mirrored. The run starts here: the started event and
// the status push follow the prompt, like the real pipeline's first frames.
// Shared by the public PLAY command and automatic continuation so both open
// the same session and emit the same events.
// The small delay mirrors the real command's IPC+HTTP round trip: a second
// activation inside the flight window hits the single-flight guard, the same
// window the backend's registry holds.
async function dispatchFlight(taskId: number, promptText: string): Promise<void> {
  if (dispatchInFlight.has(taskId)) {
    throw new Error(IN_FLIGHT_ERROR);
  }
  dispatchInFlight.add(taskId);
  try {
    await new Promise((resolve) => setTimeout(resolve, 40));
    requireService();
    const task = state.tasks.find((t) => t.id === taskId);
    if (!task) throw new Error(`task ${taskId} not found`);
    // The status gate: a status without a phase contract refuses before any
    // session is created, like the backend's.
    if (phaseContract(task.status) === undefined) {
      throw new Error(
        `the status ${task.status} has no dispatch contract: dispatch works only from explore, propose, apply, verify and archive`,
      );
    }
    const project = state.projects.find((p) => p.id === task.projectId);
    if (!project) throw new Error(`project ${task.projectId} not found`);
    const workdir = project.workdir?.trim() ?? "";
    if (workdir === "") {
      throw new Error(
        "the project has no working directory: set one before dispatching",
      );
    }
    // A fresh session in the current working directory; the run record is
    // appended and every earlier session stays untouched.
    const session: AgentSessionRow = {
      id: `ses_${state.agent.nextSessionId++}`,
      directory: workdir,
      outcome: null,
      running: false,
      permissions: [],
    };
    state.agent.sessions.push(session);
    state.agent.runs.push({
      taskId,
      sessionId: session.id,
      directory: workdir,
      dispatchStatus: task.status,
    });
    const messageId = `msg_${String(state.agent.nextMessageId++).padStart(16, "0")}`;
    // Idempotent by message id: a retry never echoes twice.
    if (!state.agent.prompts.some((p) => p.messageId === messageId)) {
      state.agent.prompts.push({ sessionId: session.id, text: promptText, messageId });
    }
    // The dispatch prompt is message zero of the thread (3.4): stored under
    // the same id the service stored it under.
    appendThreadMessage({
      id: messageId,
      taskId,
      sessionId: session.id,
      role: "user",
      kind: "prompt",
      text: promptText,
      answeredAt: null,
      createdAt: Date.now(),
    });
    session.running = true;
    session.outcome = null;
    // A new run closes every abandoned pending question of the task.
    resolvePendingAsksAfterDelivery(taskId);
    persist();
    attentionStarted(taskId, session.id);
    emitSessionEvent(taskId, session.id, "session.execution.started", {});
    pushStatus(taskId);
  } finally {
    dispatchInFlight.delete(taskId);
  }
}

export async function agentDispatch(taskId: number, promptText: string): Promise<void> {
  requireIntegrationEnabled();
  await dispatchFlight(taskId, promptText);
}

// Port of agent_dispatch::interrupt: the current run stops, the interrupted
// outcome arrives through the event stream, and the board column never moves.
export function agentInterrupt(taskId: number): void {
  requireIntegrationEnabled();
  requireService();
  const run = latestRun(taskId);
  if (!run) {
    throw new Error("this task has no OpenCode session to interrupt");
  }
  const session = state.agent.sessions.find((s) => s.id === run.sessionId);
  // Interrupting an idle or gone session cancels nothing, like the service —
  // but the accepted interrupt still closes any pending ask question.
  if (!session || !session.running) {
    resolvePendingAsksAfterDelivery(taskId);
    return;
  }
  session.running = false;
  session.outcome = "interrupted";
  const task = state.tasks.find((t) => t.id === taskId);
  if (task) {
    // The user's STOP stays silent: suppression is keyed by session id.
    attentionSuppressSession(session.id);
    attentionTerminal(task.id, task.projectId, session.id, "interrupted");
  }
  resolvePendingAsksAfterDelivery(taskId);
  persist();
  emitSessionEvent(taskId, session.id, "session.execution.interrupted", {});
  pushStatus(taskId);
}

// Port of agent_dispatch::agent_statuses: every task's current run resolved
// state, ordered by task id — one row per task, the most recent run. Without
// a service the whole command fails like the backend's registration check;
// one gone session only colors its own row.
export function agentStatuses(): AgentStatusDto[] {
  requireIntegrationEnabled();
  requireService();
  // The most recent run per task, mirroring the server's list resolution.
  const latest = new Map<number, AgentRunRow>();
  for (const run of state.agent.runs) latest.set(run.taskId, run);
  return [...latest.values()]
    .toSorted((a, b) => a.taskId - b.taskId)
    .map((run) => statusForTask(run.taskId));
}

// Port of agent_dispatch::statusForTask: the session outcome plus its
// pending approvals, and the task's pending ask question — database state
// that rides along with the session-derived row. A session gone from the
// service surfaces as the row's error, mirroring the backend's HTTP 404
// describe.
function pendingAskFor(taskId: number): boolean {
  repairStaleAsks(taskId);
  return state.agent.messages.some(
    (m) => m.taskId === taskId && m.kind === "ask_question" && m.answeredAt === null,
  );
}

function statusForTask(taskId: number): AgentStatusDto {
  const run = latestRun(taskId);
  const session = run
    ? state.agent.sessions.find((s) => s.id === run.sessionId)
    : undefined;
  if (!run || !session) {
    return {
      taskId,
      sessionId: run?.sessionId ?? "",
      outcome: null,
      permissions: [],
      pendingQuestion: pendingAskFor(taskId),
      error: "OpenCode answered with HTTP 404",
    };
  }
  return {
    taskId,
    sessionId: session.id,
    outcome: session.outcome,
    permissions: session.permissions.map((p) => ({
      ...p,
      resources: [...p.resources],
    })),
    pendingQuestion: pendingAskFor(taskId),
    error: null,
  };
}

function pushStatus(taskId: number): void {
  emitAgentEvent({ kind: "status", status: statusForTask(taskId) });
}

function emitAutoDispatchError(
  taskId: number,
  completedSessionId: string,
  message: string,
): void {
  emitAgentEvent({
    kind: "status",
    status: {
      taskId,
      sessionId: completedSessionId,
      outcome: "succeeded",
      permissions: [],
      pendingQuestion: false,
      error: message,
    },
  });
}

// Port of the backend's automatic continuation: evaluated only on a live
// successful finishRun; status pushes, resync reads, loaded state, failed or
// interrupted outcomes and manual moves never call it. The completed session
// id is consumed before any gate, so duplicate live success frames can never
// retry a skipped or failed attempt.
async function attemptAutoFollow(taskId: number, completedSessionId: string): Promise<void> {
  if (autoFollowConsumed.has(completedSessionId)) return;
  autoFollowConsumed.add(completedSessionId);
  const run = latestRun(taskId);
  if (!run || run.sessionId !== completedSessionId) return;
  const origin = run.dispatchStatus;
  if (origin === null) return;
  const target = FORWARD_TARGETS[origin];
  if (target === undefined) return;
  if (phaseContract(target) === undefined) return;
  const task = state.tasks.find((t) => t.id === taskId);
  if (!task || task.status !== target) return;
  if (pendingAskFor(taskId)) return;
  const integration = agentIntegrationStatus();
  if (!integration.enabled || integration.provider !== DEFAULT_PROVIDER) return;
  if (dispatchInFlight.has(taskId)) return;
  const project = state.projects.find((p) => p.id === task.projectId);
  if (!project) {
    emitAutoDispatchError(taskId, completedSessionId, `project ${task.projectId} not found`);
    return;
  }
  const contract = phaseContract(target);
  if (contract === undefined) return;
  const prompt = renderAgentPrompt(contract, task, project.name);
  try {
    await dispatchFlight(taskId, prompt);
  } catch (error) {
    if (error instanceof Error && error.message === IN_FLIGHT_ERROR) return;
    const message = error instanceof Error ? error.message : String(error);
    emitAutoDispatchError(taskId, completedSessionId, message);
  }
}

function emitSessionEvent(
  taskId: number,
  sessionId: string,
  event: string,
  data: Record<string, unknown>,
): void {
  emitAgentEvent({ kind: "event", taskId, event, data: { sessionID: sessionId, ...data } });
}

// The permission reply the approval overlay sends: `once` or `reject`. A
// request already answered elsewhere is stale — it resolves silently like
// the backend's Stale, never as an error. The run keeps going; the scripted
// outcome finishes it.
export function agentReplyPermission(
  requestId: string,
  decision: "once" | "reject",
): "applied" | "stale" {
  requireIntegrationEnabled();
  requireService();
  for (const session of state.agent.sessions) {
    if (!session.permissions.some((p) => p.id === requestId)) continue;
    session.permissions = session.permissions.filter((p) => p.id !== requestId);
    // The reply reaches a card only through the task's current run: the
    // backend resolves the current session the same way.
    const run = state.agent.runs.find(
      (r) => r.sessionId === session.id && latestRun(r.taskId) === r,
    );
    persist();
    if (run) {
      attentionPermissionReplied(run.taskId, session.id, requestId);
      emitSessionEvent(run.taskId, session.id, "permission.replied", {
        id: requestId,
        decision,
      });
      pushStatus(run.taskId);
    }
    return "applied";
  }
  return "stale";
}

// ---- the task chat thread ----

// The thread's write side: one row in, stored as the server would store it.
// Idempotent by message id, like the server's append — a repeat stores
// nothing new.
function appendThreadMessage(row: AgentMessageRow): void {
  if (state.agent.messages.some((m) => m.id === row.id)) return;
  state.agent.messages.push(row);
}

// The thread's total order: creation time first, the row id breaking ties
// within a millisecond — shared by the listing and stale-ask repair.
function compareThreadOrder(a: AgentMessageRow, b: AgentMessageRow): number {
  return a.createdAt - b.createdAt || a.id.localeCompare(b.id);
}

// Port of task_messages::repair_stale_asks: a pending ask with a user prompt
// ordered after it in the same task's thread is stale and resolved. Scoped
// to one task when given; idempotent; persisted like other mock state.
function repairStaleAsks(taskId?: number): number {
  const now = Date.now();
  let changed = 0;
  for (const question of state.agent.messages) {
    if (question.kind !== "ask_question" || question.answeredAt !== null) continue;
    if (taskId !== undefined && question.taskId !== taskId) continue;
    const hasLaterPrompt = state.agent.messages.some(
      (message) =>
        message.taskId === question.taskId &&
        message.role === "user" &&
        message.kind === "prompt" &&
        compareThreadOrder(message, question) > 0,
    );
    if (hasLaterPrompt) {
      question.answeredAt = now;
      changed += 1;
    }
  }
  if (changed > 0) persist();
  return changed;
}

// Port of task_messages::resolve_pending_asks: one task-scoped statement
// closes every pending ask question, including any older open one.
function resolvePendingAsks(taskId: number): number {
  const now = Date.now();
  let resolved = 0;
  for (const message of state.agent.messages) {
    if (
      message.taskId === taskId &&
      message.kind === "ask_question" &&
      message.answeredAt === null
    ) {
      message.answeredAt = now;
      resolved += 1;
    }
  }
  return resolved;
}

// The shared post-delivery helper: resolve the task's pending asks and clear
// the attention observation so the next ask is a fresh transition.
function resolvePendingAsksAfterDelivery(taskId: number): void {
  resolvePendingAsks(taskId);
  attentionQuestionAnswered(taskId);
  persist();
}

// Port of the `task_message_list` command: the task's thread in order —
// creation time first, the row id breaking ties within a millisecond.
export function taskMessageList(taskId: number): TaskMessageDto[] {
  repairStaleAsks(taskId);
  return state.agent.messages
    .filter((m) => m.taskId === taskId)
    .toSorted(compareThreadOrder)
    .map((m) => ({ ...m }));
}

// The scripted undeliverable send: when set, the next follow-up fails with
// the service's refusal and the thread stays unchanged. Cleared by reset().
let failNextSendFlag = false;

// Port of agent_dispatch::send_follow_up: send first, persist second — an
// undeliverable send enters nothing. The current session gone from the
// service (the backend's 404) recreates an unseeded session in the project's
// working directory and appends a new run; the thread keeps its old rows
// under their old session ids.
export async function agentSendFollowUp(taskId: number, text: string): Promise<void> {
  requireIntegrationEnabled();
  await new Promise((resolve) => setTimeout(resolve, 40));
  requireService();
  if (failNextSendFlag) {
    failNextSendFlag = false;
    throw new Error("OpenCode answered with HTTP 500");
  }
  const run = latestRun(taskId);
  if (!run) throw new Error("this task has no OpenCode session");
  let session = state.agent.sessions.find((s) => s.id === run.sessionId);
  if (!session) {
    // The session is gone: a fresh session in the current working directory
    // carries the follow-up, unseeded — no history, no seeding — and the run
    // log gains a row for it.
    const task = state.tasks.find((t) => t.id === taskId);
    if (!task) throw new Error(`task ${taskId} not found`);
    const project = state.projects.find((p) => p.id === task.projectId);
    const workdir = project?.workdir?.trim() ?? "";
    if (workdir === "") {
      throw new Error(
        "the project has no working directory: set one before dispatching",
      );
    }
    session = {
      id: `ses_${state.agent.nextSessionId++}`,
      directory: workdir,
      outcome: null,
      running: false,
      permissions: [],
    };
    state.agent.sessions.push(session);
    state.agent.runs.push({
      taskId,
      sessionId: session.id,
      directory: workdir,
      dispatchStatus: null,
    });
  }
  const messageId = `msg_${String(state.agent.nextMessageId++).padStart(16, "0")}`;
  state.agent.prompts.push({ sessionId: session.id, text, messageId });
  appendThreadMessage({
    id: messageId,
    taskId,
    sessionId: session.id,
    role: "user",
    kind: "prompt",
    text,
    answeredAt: null,
    createdAt: Date.now(),
  });
  // Any delivered reply closes every pending question of the task.
  resolvePendingAsksAfterDelivery(taskId);
  persist();
}

// Port of agent_dispatch::answer_question: validate the question, send the
// text through the follow-up route (send first, persist second) — the
// follow-up's shared resolution closes every pending ask question only once
// delivery succeeded. An undeliverable answer leaves them pending with its
// error, and a question that is not pending anymore is refused before
// anything is sent.
export async function agentAnswerQuestion(questionId: string, text: string): Promise<void> {
  requireIntegrationEnabled();
  await new Promise((resolve) => setTimeout(resolve, 40));
  requireService();
  const question = state.agent.messages.find((m) => m.id === questionId);
  if (!question) throw new Error("this question no longer exists");
  if (question.kind !== "ask_question" || question.answeredAt !== null) {
    throw new Error("this question is not awaiting an answer");
  }
  await agentSendFollowUp(question.taskId, text);
}

// ---- the scripted transitions (window.__tpMock.agent) ----

function setServiceRunning(running: boolean): void {
  state.agent.serviceRunning = running;
  persist();
}

function setServiceFailure(code: string | null): void {
  state.agent.serviceFailure = code;
  persist();
}

function mappedSession(taskId: number): AgentSessionRow {
  const run = latestRun(taskId);
  const session = run
    ? state.agent.sessions.find((s) => s.id === run.sessionId)
    : undefined;
  if (!session) throw new Error(`task ${taskId} has no OpenCode session`);
  return session;
}

function raisePermission(
  taskId: number,
  request: { action: string; resources: string[]; message?: string | null },
): AgentPermissionReq {
  const session = mappedSession(taskId);
  const permission: AgentPermissionReq = {
    id: `pr_${state.agent.nextRequestId++}`,
    action: request.action,
    resources: [...request.resources],
    message: request.message ?? null,
  };
  session.permissions.push(permission);
  persist();
  const task = state.tasks.find((t) => t.id === taskId);
  if (task) {
    attentionPermissionAsked(taskId, task.projectId, session.id, permission.id);
  }
  // mappedSession resolved a run, so the task is mapped and the status push
  // reaches a card.
  emitSessionEvent(taskId, session.id, "permission.asked", { id: permission.id });
  pushStatus(taskId);
  return { ...permission };
}

function replyTo(taskId: number, text: string): void {
  const session = mappedSession(taskId);
  const messageId = `msg_${String(state.agent.nextMessageId++).padStart(16, "0")}`;
  appendThreadMessage({
    id: messageId,
    taskId,
    sessionId: session.id,
    role: "agent",
    kind: "reply",
    text,
    answeredAt: null,
    createdAt: Date.now(),
  });
  persist();
  // The event the real service emits when an assistant message part lands:
  // the thread view refetches on it, like on any frame of a mapped session.
  emitSessionEvent(taskId, session.id, "message.part.updated", {
    messageID: messageId,
  });
}

function failNextSend(): void {
  failNextSendFlag = true;
}

function finishRun(taskId: number, outcome: "succeeded" | "failed"): void {
  const session = mappedSession(taskId);
  session.running = false;
  session.outcome = outcome;
  persist();
  const task = state.tasks.find((t) => t.id === taskId);
  if (task) {
    attentionTerminal(taskId, task.projectId, session.id, outcome);
  }
  emitSessionEvent(taskId, session.id, `session.execution.${outcome}`, {});
  pushStatus(taskId);
  if (outcome === "succeeded") {
    void attemptAutoFollow(taskId, session.id);
  }
}

function dropSession(taskId: number): void {
  const run = latestRun(taskId);
  if (!run) throw new Error(`task ${taskId} has no OpenCode session`);
  state.agent.sessions = state.agent.sessions.filter((s) => s.id !== run.sessionId);
  persist();
  // The run stays on purpose: the next resolve reports the gone session
  // as the row's error, which is how the card's error state gets exercised.
}

function moveTaskAsAgent(taskId: number, status: string): TaskDto {
  const task = state.tasks.find((t) => t.id === taskId);
  if (!task) throw new Error(`task ${taskId} not found`);
  // The agent's write-back: the mirrored moveTask through the status rows
  // (appended at the end of the target column), then the same invalidation
  // the real MCP mutation triggers.
  const moved = moveTask(taskId, status, Number.MAX_SAFE_INTEGER);
  emitMcpChanged({ kind: "task-move", projectId: task.projectId });
  return moved;
}

// The agent's ask write-back: the `agent_ask` MCP call's thread row — a
// pending ask question under a fresh id, session-less like the real row —
// plus the change notification the revision advance triggers, so the card
// flips to waiting-for-answer and the thread picks the question up through
// the same invalidation. Unknown tasks fail like the real pre-check.
function ask(taskId: number, question: string): TaskMessageDto {
  const task = state.tasks.find((t) => t.id === taskId);
  if (!task) throw new Error(`task ${taskId} not found`);
  const message: AgentMessageRow = {
    id: `msg_${String(state.agent.nextMessageId++).padStart(16, "0")}`,
    taskId,
    sessionId: null,
    role: "agent",
    kind: "ask_question",
    text: question,
    answeredAt: null,
    createdAt: Date.now(),
  };
  appendThreadMessage(message);
  persist();
  attentionAskPending(taskId);
  emitMcpChanged({ kind: "project", projectId: task.projectId });
  return { ...message };
}

function agentStateSnapshot(): AgentServiceState {
  return structuredClone(state.agent);
}
