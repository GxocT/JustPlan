import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { downscaleImage, pickImageFile } from "./image";
import type {
  AgentConnectionDto,
  AgentEventPayload,
  AgentIntegrationDto,
  AgentStatusDto,
  BoardDto,
  DatabaseInfoDto,
  McpChangedEvent,
  McpStatusDto,
  ProjectDto,
  ServerStatusDto,
  StatusDto,
  TaskDto,
  WeekViewDto,
} from "./types";

export const SETTINGS_KEYS = {
  lastActiveProject: "last_active_project",
  theme: "theme",
  language: "language",
  clampEnabled: "board.clamp.enabled",
  clampLines: "board.clamp.lines",
  agentPrompt: "board.agent.prompt",
  agentDispatchPrompt: "board.agent.dispatch.prompt",
} as const;

// Built-in fallback for the agent prompt template: used whenever the stored
// value is missing or empty, so a fresh database still copies a useful command.
export const DEFAULT_AGENT_PROMPT =
  "Execute the task with task_id: [task_id] from JustPlan, project [project_name]";

// Built-in fallback for the dispatch prompt template: the task fields plus the
// write-back instruction. The agent reads the board with `task_list` and moves
// the task with `task_move`; no specific status key or column count is named,
// so the default stays valid on every board.
export const DEFAULT_AGENT_DISPATCH_PROMPT =
  "Execute the task with task_id: [task_id] from JustPlan, project [project_name]. " +
  "Title: [title]. Description: [description]. Current status: [status]. " +
  "When the work is done, write the outcome back to JustPlan: read the board with task_list, " +
  "then move the task to the status matching its result with task_move.";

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
  addTask: (projectId: number, status: string, title: string, description: string) =>
    hasTauriIpc
      ? invoke<TaskDto>("add_task", { projectId, status, title, description })
      : (mock(m => m.addTask(projectId, status, title, description)) as Promise<TaskDto>),
  updateTask: (id: number, title: string, description: string) =>
    hasTauriIpc
      ? invoke<TaskDto>("update_task", { id, title, description })
      : (mock(m => m.updateTask(id, title, description)) as Promise<TaskDto>),
  deleteTask: (id: number) =>
    hasTauriIpc
      ? invoke<void>("delete_task", { id })
      : (mock(m => m.deleteTask(id)) as Promise<void>),
  getBoard: (projectId: number) =>
    hasTauriIpc
      ? invoke<BoardDto>("get_board", { projectId })
      : (mock(m => m.getBoard(projectId)) as Promise<BoardDto>),
  moveTask: (taskId: number, targetStatus: string, targetIndex: number) =>
    hasTauriIpc
      ? invoke<TaskDto>("move_task", { taskId, targetStatus, targetIndex })
      : (mock(m => m.moveTask(taskId, targetStatus, targetIndex)) as Promise<TaskDto>),
  // Status creation goes straight to the backend: the capacity limit lives
  // only in the database trigger and the rejection travels back unchanged.
  // No screen calls it yet; the browser harness exercises statuses through
  // its own mock hook.
  addStatus: (key: string, position: number, labelKey: string) =>
    invoke<StatusDto>("status_create", { key, position, labelKey }),
  getWeekView: () =>
    hasTauriIpc
      ? invoke<WeekViewDto>("get_week_view")
      : (mock(m => m.getWeekView()) as Promise<WeekViewDto>),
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
  validateDatabase: (path: string) =>
    hasTauriIpc
      ? invoke<boolean>("validate_database", { path })
      : (mock(m => m.validateDatabase(path)) as Promise<boolean>),
  loadDatabase: (path: string) =>
    hasTauriIpc
      ? invoke<DatabaseInfoDto>("load_database", { path })
      : (mock(m => m.loadDatabase(path)) as Promise<DatabaseInfoDto>),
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
  // The stopped-service action: starts the installed service through the
  // SCM; the SCM's answer travels back unchanged.
  startService: () =>
    hasTauriIpc
      ? invoke<void>("start_service")
      : (mock(m => m.startService()) as Promise<void>),
  setMcpEnabled: (enabled: boolean) =>
    hasTauriIpc
      ? invoke<McpStatusDto>("mcp_set_enabled", { enabled })
      : (mock(m => m.setMcpEnabled(enabled)) as Promise<McpStatusDto>),
  setMcpPort: (port: number) =>
    hasTauriIpc
      ? invoke<McpStatusDto>("mcp_set_port", { port })
      : (mock(m => m.setMcpPort(port)) as Promise<McpStatusDto>),
  // Native file picker under Tauri: any file name is allowed, only the file
  // content decides whether it is a JustPlan database. The harness has no
  // filesystem, so it prompts for a simulated path instead.
  pickDatabaseFile: async (): Promise<string | null> => {
    if (!hasTauriIpc) {
      return (await mock(m => m.pickDatabaseFile())) as string | null;
    }
    const { open } = await import("@tauri-apps/plugin-dialog");
    const selected = await open({
      directory: false,
      multiple: false,
      filters: [
        {
          name: "JustPlan database",
          extensions: ["db", "sqlite", "sqlite3"],
        },
      ],
    });
    return typeof selected === "string" ? selected : null;
  },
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
  // The approval overlay's decision: `allow` maps to `once`/`reject`. A
  // request already resolved elsewhere resolves silently (stale, not an
  // error); the status resync tells the card what happened.
  agentReplyPermission: (taskId: number, requestId: string, allow: boolean) =>
    hasTauriIpc
      ? invoke<void>("agent_reply_permission", { taskId, requestId, allow })
      : mock(m => {
          m.agentReplyPermission(requestId, allow ? "once" : "reject");
        }),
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
