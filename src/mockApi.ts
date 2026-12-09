// Browser stand-in for the Rust command layer (test harness only; never active
// under Tauri - see api.ts). Mirrors src-tauri/src/{projects,tasks,week}.rs
// rules: name/title/description validation, chip_label, append-at-end,
// move-with-renumbering, the status rows seeded like the V3 migration and the
// week view that attaches every `todo` task to today. State persists in
// localStorage["tp.mock.v1"] so a reload restores the same projects, tasks,
// status rows, column order and settings; `?mockreset` on the URL or
// window.__tpMock.reset() drops it back to the fresh-install empty state, and
// window.__tpMock.addStatus()/removeStatus() insert and remove status rows.

import type {
  BoardDto,
  DatabaseInfoDto,
  McpStatusDto,
  ProjectDto,
  StatusDto,
  TaskDto,
  WeekViewDto,
} from "./types";
import { chipLabel, graphemeCount } from "./utils";

const PALETTE_LEN = 16;
const STORAGE_KEY = "tp.mock.v1";
const MAX_ICON_IMAGE_BYTES = 512 * 1024;
const IMAGE_DATA_URL = /^data:image\/(?:png|jpeg|webp|gif|bmp);base64,[A-Za-z0-9+/]+={0,2}$/;

interface ProjectRow {
  id: number;
  name: string;
  colorIndex: number;
  iconImage: string | null;
}

interface TaskRow {
  id: number;
  projectId: number;
  title: string;
  description: string | null;
  status: string;
  position: number;
}

// The status rows seeded like the V3 migration: the four starter columns and
// their language-catalog entries. The harness never defines a set of its own;
// window.__tpMock.addStatus()/removeStatus() edit these rows.
function seedStatuses(): StatusDto[] {
  return [
    { key: "backlog", position: 0, labelKey: "column.backlog" },
    { key: "todo", position: 1, labelKey: "column.todo" },
    { key: "in_progress", position: 2, labelKey: "column.inProgress" },
    { key: "done", position: 3, labelKey: "column.done" },
  ];
}

interface MockState {
  projects: ProjectRow[];
  tasks: TaskRow[];
  statuses: StatusDto[];
  nextProjectId: number;
  nextTaskId: number;
  colorCursor: number;
  settings: Record<string, string>;
}

function emptyState(): MockState {
  return {
    projects: [],
    tasks: [],
    statuses: seedStatuses(),
    nextProjectId: 1,
    nextTaskId: 1,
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
      return parsed;
    } catch {
      // A corrupt entry is treated like no stored state.
    }
  }
  return emptyState();
}

let state: MockState = hydrate();

// Rewrite the storage entry after every mutation.
function persist(): void {
  localStorage.setItem(STORAGE_KEY, JSON.stringify(state));
}

// Discard the stored state and return to the fresh-install state in memory.
function reset(): void {
  localStorage.removeItem(STORAGE_KEY);
  state = emptyState();
}

declare global {
  interface Window {
    __tpMock?: {
      reset(): void;
      addStatus(key: string, labelKey?: string): StatusDto;
      removeStatus(key: string): void;
    };
  }
}
window.__tpMock = { reset, addStatus, removeStatus };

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

export function listProjects(): ProjectDto[] {
  return state.projects.map(projectRow);
}

export function addProject(name: string): ProjectDto {
  const trimmed = validateName(name);
  // Divergence from the backend's random palette pick: the harness assigns
  // colors round-robin from the persisted cursor so screenshots stay
  // reproducible across reloads.
  const project = { id: state.nextProjectId++, name: trimmed, colorIndex: state.colorCursor++ % PALETTE_LEN, iconImage: null };
  state.projects.push(project);
  persist();
  return projectRow(project);
}

export function updateProject(
  id: number,
  name: string,
  colorIndex: number,
  iconImage: string | null,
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
  persist();
  return projectRow(project);
}

export function deleteProject(id: number): void {
  // Mirrors the FK ON DELETE CASCADE: tasks of the project go with it.
  state.projects = state.projects.filter((p) => p.id !== id);
  state.tasks = state.tasks.filter((t) => t.projectId !== id);
  persist();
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
): TaskDto {
  validateStatus(status);
  const trimmed = validateTitle(title);
  const desc = validateDescription(description);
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
  persist();
  return taskRowCopy(task);
}

export function updateTask(id: number, title: string, description: string): TaskDto {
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
  persist();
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

function localDate(d: Date): string {
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${d.getFullYear()}-${m}-${day}`;
}

// Port of week.rs::get_week_view: seven local days from today; every `todo`
// task attaches to today, ordered by project id, position, id.
export function getWeekView(): WeekViewDto {
  const now = new Date();
  const days = Array.from({ length: 7 }, (_, offset) => ({
    date: localDate(new Date(now.getFullYear(), now.getMonth(), now.getDate() + offset)),
    tasks: [] as { id: number; projectId: number; title: string }[],
  }));
  const todoTasks = state.tasks
    .filter((t) => t.status === "todo")
    .toSorted(
      (a, b) =>
        a.projectId - b.projectId || a.position - b.position || a.id - b.id,
    )
    .map((t) => ({ id: t.id, projectId: t.projectId, title: t.title }));
  days[0].tasks = todoTasks;
  return { days };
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

// Any non-empty path without the word "invalid" validates, so the disabled
// Load path stays testable in the harness.
export function validateDatabase(path: string): boolean {
  const trimmed = path.trim();
  return trimmed !== "" && !trimmed.toLowerCase().includes("invalid");
}

export function loadDatabase(path: string): DatabaseInfoDto {
  const trimmed = path.trim();
  if (!validateDatabase(trimmed)) {
    throw new Error("not a valid JustPlan database file");
  }
  state.settings[DB_PATH_KEY] = trimmed;
  persist();
  return getDatabaseInfo();
}

export function pickDatabaseFile(): string | null {
  const next = window.prompt(
    'Simulated database file (include "invalid" to test a rejected path)',
    getDatabaseInfo().path,
  );
  const trimmed = next?.trim() ?? "";
  return trimmed === "" ? null : trimmed;
}

// MCP lifecycle mirror (ports.rs settings rules): there is no real listener in
// the browser harness, so `running` simply tracks the stored preference. The
// port range and the defaults match the backend commands.
const MCP_ENABLED_KEY = "mcp.enabled";
const MCP_PORT_KEY = "mcp.port";
const DEFAULT_MCP_PORT = 47821;
const MIN_MCP_PORT = 1024;
const MAX_MCP_PORT = 65535;

export function mcpStatus(): McpStatusDto {
  const enabled = state.settings[MCP_ENABLED_KEY] === "1";
  const port = Number(state.settings[MCP_PORT_KEY] ?? DEFAULT_MCP_PORT);
  return {
    enabled,
    port,
    running: enabled,
    endpoint: `http://127.0.0.1:${port}/mcp`,
    error: null,
  };
}

export function setMcpEnabled(enabled: boolean): McpStatusDto {
  state.settings[MCP_ENABLED_KEY] = enabled ? "1" : "0";
  persist();
  return mcpStatus();
}

export function setMcpPort(port: number): McpStatusDto {
  if (!Number.isInteger(port) || port < MIN_MCP_PORT || port > MAX_MCP_PORT) {
    throw new Error(`port ${port} is outside the accepted range`);
  }
  state.settings[MCP_PORT_KEY] = String(port);
  persist();
  return mcpStatus();
}
