import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { downscaleImage, pickAttachmentFiles, pickImageFile, prepareAttachment } from "./image";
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

export const SETTINGS_KEYS = {
  lastActiveProject: "last_active_project",
  theme: "theme",
  language: "language",
} as const;

// Browser test harness: without the Tauri IPC the command layer is served by
// the in-memory mock (src/mockApi.ts). Under Tauri - dev or release - the mock
// module is never loaded and every call goes to the Rust backend.
const hasTauriIpc = "__TAURI_INTERNALS__" in window;
type MockModule = typeof import("./mockApi");
let mockModule: Promise<MockModule> | undefined;
const mock = (call: (m: MockModule) => unknown): Promise<unknown> =>
  (mockModule ??= import("./mockApi")).then(call);

// Typed wrappers over the Rust commands; every rule lives backend-side.
export const api = {
  listProjects: () =>
    hasTauriIpc
      ? invoke<ProjectDto[]>("list_projects")
      : (mock(m => m.listProjects()) as Promise<ProjectDto[]>),
  addProject: (name: string) =>
    hasTauriIpc
      ? invoke<ProjectDto>("add_project", { name })
      : (mock(m => m.addProject(name)) as Promise<ProjectDto>),
  updateProject: (
    id: number,
    name: string,
    colorIndex: number,
    iconImage: string | null,
    workdir: string | null = null,
  ) =>
    hasTauriIpc
      ? invoke<ProjectDto>("update_project", { id, name, colorIndex, iconImage, workdir })
      : (mock(m => m.updateProject(id, name, colorIndex, iconImage, workdir)) as Promise<ProjectDto>),
  readProjectImage: (path: string) =>
    hasTauriIpc
      ? invoke<string>("read_project_image", { path })
      : (mock(m => m.readProjectImage(path)) as Promise<string>),
  // Platform picker: a native file dialog under Tauri, a file input in the
  // browser harness; both feed the same downscale step.
  pickProjectImage: async (): Promise<string | null> => {
    if (!hasTauriIpc) {
      const source = await pickImageFile();
      return source ? downscaleImage(source) : null;
    }
    const { open } = await import("@tauri-apps/plugin-dialog");
    const selected = await open({
      multiple: false,
      directory: false,
      filters: [
        { name: "Images", extensions: ["png", "jpg", "jpeg", "webp", "gif", "bmp"] },
      ],
    });
    if (typeof selected !== "string") return null;
    const source = await invoke<string>("read_project_image", { path: selected });
    return downscaleImage(source);
  },
  deleteProject: (id: number) =>
    hasTauriIpc
      ? invoke<void>("delete_project", { id })
      : (mock(m => m.deleteProject(id)) as Promise<void>),
  // Native folder picker under Tauri: returns the chosen directory or null
  // when the user cancels; the harness prompts for a simulated path instead.
  pickDirectory: async (): Promise<string | null> => {
    if (!hasTauriIpc) {
      return (await mock(m => m.pickDirectory())) as string | null;
    }
    const { open } = await import("@tauri-apps/plugin-dialog");
    const selected = await open({ directory: true, multiple: false });
    return typeof selected === "string" ? selected : null;
  },
  // The optional image batch rides along with the creation: the task and
  // its images commit as one operation. Absent means none.
  addTask: (
    projectId: number,
    status: string,
    title: string,
    description: string,
    images: string[] = [],
  ) =>
    hasTauriIpc
      ? invoke<TaskDto>("add_task", { projectId, status, title, description, images })
      : (mock(m => m.addTask(projectId, status, title, description, images)) as Promise<TaskDto>),
  updateTask: (id: number, title: string, description: string) =>
    hasTauriIpc
      ? invoke<TaskDto>("update_task", { id, title, description })
      : (mock(m => m.updateTask(id, title, description)) as Promise<TaskDto>),
  deleteTask: (id: number) =>
    hasTauriIpc
      ? invoke<void>("delete_task", { id })
      : (mock(m => m.deleteTask(id)) as Promise<void>),
  // The task attachments: a listing carries metadata only; the bytes travel
  // solely through the on-demand read. The mutating pair is all-or-nothing,
  // and the rejection travels back unchanged for the view to name it.
  listTaskAttachments: (taskId: number) =>
    hasTauriIpc
      ? invoke<AttachmentDto[]>("task_attachment_list", { taskId })
      : (mock(m => m.listTaskAttachments(taskId)) as Promise<AttachmentDto[]>),
  getTaskAttachment: (taskId: number, attachmentId: number) =>
    hasTauriIpc
      ? invoke<string>("task_attachment_get", { taskId, attachmentId })
      : (mock(m => m.getTaskAttachment(taskId, attachmentId)) as Promise<string>),
  addTaskAttachments: (taskId: number, images: string[]) =>
    hasTauriIpc
      ? invoke<AttachmentDto[]>("task_attachment_add", { taskId, images })
      : (mock(m => m.addTaskAttachments(taskId, images)) as Promise<AttachmentDto[]>),
  deleteTaskAttachment: (taskId: number, attachmentId: number) =>
    hasTauriIpc
      ? invoke<void>("task_attachment_delete", { taskId, attachmentId })
      : (mock(m => m.deleteTaskAttachment(taskId, attachmentId)) as Promise<void>),
  // Platform picker for attachment images: a native multi-select under
  // Tauri, a file input in the browser harness; both feed the same prepare
  // ladder, so the rejection happens locally before anything is sent.
  // Resolves with null when the user cancels.
  pickAttachmentImages: async (): Promise<string[] | null> => {
    if (!hasTauriIpc) {
      const sources = await pickAttachmentFiles();
      if (!sources) return null;
      const prepared: string[] = [];
      for (const source of sources) prepared.push(await prepareAttachment(source));
      return prepared;
    }
    const { open } = await import("@tauri-apps/plugin-dialog");
    const selected = await open({
      multiple: true,
      directory: false,
      filters: [{ name: "Images", extensions: ["png", "jpg", "jpeg", "webp"] }],
    });
    const paths =
      selected === null
        ? []
        : Array.isArray(selected)
          ? selected
          : [selected];
    if (paths.length === 0) return null;
    const prepared: string[] = [];
    for (const path of paths) {
      const source = await invoke<string>("read_project_image", { path });
      prepared.push(await prepareAttachment(source));
    }
    return prepared;
  },
  getBoard: (projectId: number) =>
    hasTauriIpc
      ? invoke<BoardDto>("get_board", { projectId })
      : (mock(m => m.getBoard(projectId)) as Promise<BoardDto>),
  moveTask: (taskId: number, targetStatus: string, targetIndex: number) =>
    hasTauriIpc
      ? invoke<TaskDto>("move_task", { taskId, targetStatus, targetIndex })
      : (mock(m => m.moveTask(taskId, targetStatus, targetIndex)) as Promise<TaskDto>),
  moveProject: (projectId: number, targetIndex: number) =>
    hasTauriIpc
      ? invoke<ProjectDto>("move_project", { projectId, targetIndex })
      : (mock(m => m.moveProject(projectId, targetIndex)) as Promise<ProjectDto>),
  // Status creation goes straight to the backend: the capacity limit lives
  // only in the database trigger and the rejection travels back unchanged.
  // No screen calls it yet; the browser harness exercises statuses through
  // its own mock hook.
  addStatus: (key: string, position: number, labelKey: string) =>
    invoke<StatusDto>("status_create", { key, position, labelKey }),
  getSetting: (key: string) =>
    hasTauriIpc
      ? invoke<string | null>("get_setting", { key })
      : (mock(m => m.getSetting(key)) as Promise<string | null>),
  setSetting: (key: string, value: string) =>
    hasTauriIpc
      ? invoke<void>("set_setting", { key, value })
      : (mock(m => m.setSetting(key, value)) as Promise<void>),
  getDatabaseInfo: () =>
    hasTauriIpc
      ? invoke<DatabaseInfoDto>("get_database_info")
      : (mock(m => m.getDatabaseInfo()) as Promise<DatabaseInfoDto>),
  mcpStatus: () =>
    hasTauriIpc
      ? invoke<McpStatusDto>("mcp_status")
      : (mock(m => m.mcpStatus()) as Promise<McpStatusDto>),
  // The server connection snapshot behind the server-unavailable state:
  // mode, liveness and the reason. Composed backend-side, never fails.
  serverStatus: () =>
    hasTauriIpc
      ? invoke<ServerStatusDto>("server_status")
      : (mock(m => m.serverStatus()) as Promise<ServerStatusDto>),
  // The client's own version: the Tauri app version under Tauri, the
  // harness's fixed mirror otherwise. Compared with the server-reported
  // version for the update-required state (design D11).
  clientVersion: () =>
    hasTauriIpc
      ? getVersion()
      : (mock(m => m.clientVersion()) as Promise<string>),
  // The stopped-service action: starts the installed service through the
  // SCM; the SCM's answer travels back unchanged.
  startService: () =>
    hasTauriIpc
      ? invoke<void>("start_service")
      : (mock(m => m.startService()) as Promise<void>),
  // The Server group's service actions, confirmation-gated in the UI. The
  // elevated mechanics — the sidecar launch behind a single UAC prompt —
  // come with the installer tasks (6.2–6.4), and the version-match upgrade
  // with 7.1–7.2; until then the backend answers with a clear
  // not-yet-available error (design D10: the client never runs elevated).
  installService: () =>
    hasTauriIpc
      ? invoke<void>("install_service")
      : (mock(m => m.installService()) as Promise<void>),
  uninstallService: (returnData: boolean) =>
    hasTauriIpc
      ? invoke<void>("uninstall_service", { returnData })
      : (mock(m => m.uninstallService(returnData)) as Promise<void>),
  updateServer: () =>
    hasTauriIpc
      ? invoke<void>("update_server")
      : (mock(m => m.updateServer()) as Promise<void>),
  // The agent commands: dispatch renders nothing here — the caller renders
  // the prompt and sends the text; the backend owns the session lifecycle.
  agentDispatch: (taskId: number, promptText: string) =>
    hasTauriIpc
      ? invoke<void>("agent_dispatch", { taskId, promptText })
      : (mock(m => m.agentDispatch(taskId, promptText)) as Promise<void>),
  agentInterrupt: (taskId: number) =>
    hasTauriIpc
      ? invoke<void>("agent_interrupt", { taskId })
      : (mock(m => m.agentInterrupt(taskId)) as Promise<void>),
  agentStatuses: () =>
    hasTauriIpc
      ? invoke<AgentStatusDto[]>("agent_statuses")
      : (mock(m => m.agentStatuses()) as Promise<AgentStatusDto[]>),
  // Runtime-only attention counts: the state read after subscribing, the
  // active view/focus clearing report, the database-switch reset and the
  // taskbar overlay handoff (no-op in the browser harness).
  agentAttentionState: () =>
    hasTauriIpc
      ? invoke<AgentAttentionSnapshotDto>("agent_attention_state")
      : (mock(m => m.agentAttentionState()) as Promise<AgentAttentionSnapshotDto>),
  agentAttentionSetView: (activeProjectId: number | null, boardVisible: boolean) =>
    hasTauriIpc
      ? invoke<void>("agent_attention_set_view", { activeProjectId, boardVisible })
      : (mock(m => m.agentAttentionSetView(activeProjectId, boardVisible)) as Promise<void>),
  agentAttentionReset: () =>
    hasTauriIpc
      ? invoke<void>("agent_attention_reset")
      : (mock(m => m.agentAttentionReset()) as Promise<void>),
  agentAttentionSetTaskbarBadge: (count: number, description: string) =>
    hasTauriIpc
      ? invoke<void>("agent_attention_set_taskbar_badge", { count, description })
      : (mock(m => m.agentAttentionSetTaskbarBadge(count, description)) as Promise<void>),
  // The approval overlay's decision: `allow` maps to `once`/`reject`. A
  // request already resolved elsewhere resolves silently (stale, not an
  // error); the status resync tells the card what happened.
  agentReplyPermission: (taskId: number, requestId: string, allow: boolean) =>
    hasTauriIpc
      ? invoke<void>("agent_reply_permission", { taskId, requestId, allow })
      : mock(m => {
          m.agentReplyPermission(requestId, allow ? "once" : "reject");
        }),
  // The task chat thread: the listing carries role, kind, text and time per
  // message; the composer sends a follow-up — send first, persist second,
  // the refusal travels back unchanged for the view to show.
  listTaskMessages: (taskId: number) =>
    hasTauriIpc
      ? invoke<TaskMessageDto[]>("task_message_list", { taskId })
      : (mock(m => m.taskMessageList(taskId)) as Promise<TaskMessageDto[]>),
  agentSendFollowUp: (taskId: number, text: string) =>
    hasTauriIpc
      ? invoke<void>("agent_send_follow_up", { taskId, text })
      : (mock(m => m.agentSendFollowUp(taskId, text)) as Promise<void>),
  // The ask lifecycle's answer: the text goes out through the follow-up
  // route and the question is marked answered only once the delivery
  // succeeded — an undeliverable answer leaves it pending.
  agentAnswerQuestion: (questionId: string, text: string) =>
    hasTauriIpc
      ? invoke<void>("agent_answer_question", { questionId, text })
      : (mock(m => m.agentAnswerQuestion(questionId, text)) as Promise<void>),
  // The integration settings: the stored preference pair behind the Agent
  // Integration group, and the one-shot connection test whose failure
  // travels as a machine code the UI maps to its catalog.
  agentIntegrationStatus: () =>
    hasTauriIpc
      ? invoke<AgentIntegrationDto>("agent_integration_status")
      : (mock(m => m.agentIntegrationStatus()) as Promise<AgentIntegrationDto>),
  agentSetIntegrationEnabled: (enabled: boolean) =>
    hasTauriIpc
      ? invoke<AgentIntegrationDto>("agent_set_integration_enabled", { enabled })
      : (mock(m => m.agentSetIntegrationEnabled(enabled)) as Promise<AgentIntegrationDto>),
  agentSetProvider: (provider: string) =>
    hasTauriIpc
      ? invoke<AgentIntegrationDto>("agent_set_provider", { provider })
      : (mock(m => m.agentSetProvider(provider)) as Promise<AgentIntegrationDto>),
  agentTestConnection: () =>
    hasTauriIpc
      ? invoke<AgentConnectionDto>("agent_test_connection")
      : (mock(m => m.agentTestConnection()) as Promise<AgentConnectionDto>),
};

// Subscribes to the agent event stream — stream frames of mapped sessions
// and resolved status pushes — and returns the unsubscribe function. The
// browser harness serves it from the fake OpenCode service.
export function onAgentEvent(handler: (payload: AgentEventPayload) => void): () => void {
  let cancelled = false;
  let unlisten: (() => void) | undefined;
  const subscribe: Promise<() => void> = hasTauriIpc
    ? listen<AgentEventPayload>("agent-event", (event) => handler(event.payload))
    : (mock(m => m.onAgentEvent(handler)) as Promise<() => void>);
  void subscribe.then((fn) => {
    // The subscription may resolve after an immediate unmount.
    if (cancelled) fn();
    else unlisten = fn;
  });
  return () => {
    cancelled = true;
    unlisten?.();
  };
}

// Subscribes to agent-driven changes and returns the unsubscribe function.
// The browser harness serves it from the fake service's scripted write-backs.
export function onMcpChanged(handler: (event: McpChangedEvent) => void): () => void {
  let cancelled = false;
  let unlisten: (() => void) | undefined;
  const subscribe: Promise<() => void> = hasTauriIpc
    ? listen<McpChangedEvent>("mcp:changed", (event) => handler(event.payload))
    : (mock(m => m.onMcpChanged(handler)) as Promise<() => void>);
  void subscribe.then((fn) => {
    // The subscription may resolve after an immediate unmount.
    if (cancelled) fn();
    else unlisten = fn;
  });
  return () => {
    cancelled = true;
    unlisten?.();
  };
}

// Subscribes to the runtime attention channel — snapshot updates and
// chime-qualified transitions — and returns the unsubscribe function.
export function onAgentAttention(handler: (payload: AgentAttentionEventPayload) => void): () => void {
  let cancelled = false;
  let unlisten: (() => void) | undefined;
  const subscribe: Promise<() => void> = hasTauriIpc
    ? listen<AgentAttentionEventPayload>("agent-attention", (event) => handler(event.payload))
    : (mock(m => m.onAgentAttention(handler)) as Promise<() => void>);
  void subscribe.then((fn) => {
    // The subscription may resolve after an immediate unmount.
    if (cancelled) fn();
    else unlisten = fn;
  });
  return () => {
    cancelled = true;
    unlisten?.();
  };
}

// Subscribes to the server connection state and returns the unsubscribe
// function. The backend pushes it on every change, so the
// server-unavailable state appears and disappears without polling; the
// browser harness serves it from the scripted outage switch.
export function onServerState(handler: (status: ServerStatusDto) => void): () => void {
  let cancelled = false;
  let unlisten: (() => void) | undefined;
  const subscribe: Promise<() => void> = hasTauriIpc
    ? listen<ServerStatusDto>("server:state", (event) => handler(event.payload))
    : (mock(m => m.onServerState(handler)) as Promise<() => void>);
  void subscribe.then((fn) => {
    // The subscription may resolve after an immediate unmount.
    if (cancelled) fn();
    else unlisten = fn;
  });
  return () => {
    cancelled = true;
    unlisten?.();
  };
}
