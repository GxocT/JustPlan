// Browser stand-in for the Rust command layer (test harness only; never active
// under Tauri - see api.ts). Mirrors src-tauri/src/{projects,tasks,week}.rs
// rules: name/title validation, chip_label, append-at-end, move-with-
// renumbering, and the week view that attaches every `todo` task to today.
// State is in-memory: a reload starts from a fresh-install state, by design.

import type { BoardDto, ProjectDto, TaskDto, TaskStatus, WeekViewDto } from "./types";

const PALETTE_LEN = 12;

interface ProjectRow {
  id: number;
  name: string;
  colorIndex: number;
}

interface TaskRow {
  id: number;
  projectId: number;
  title: string;
  description: string | null;
  status: TaskStatus;
  position: number;
}

const STATUSES: TaskStatus[] = ["backlog", "todo", "in_progress", "done"];

let projects: ProjectRow[] = [];
let tasks: TaskRow[] = [];
let nextProjectId = 1;
let nextTaskId = 1;
let colorCursor = 0;
const settings = new Map<string, string>();

const graphemes = new Intl.Segmenter(undefined, { granularity: "grapheme" });
const graphemeCount = (s: string) => [...graphemes.segment(s)].length;

// Port of projects.rs::validate_name.
function validateName(raw: string): string {
  const trimmed = raw.trim();
  if (graphemeCount(trimmed) < 2) {
    throw new Error("project name needs at least two characters");
  }
  return trimmed;
}

// Port of projects.rs::chip_label: first letter of the first two words, then
// the first two Unicode letters of the whole name, else two graphemes.
export function chipLabel(name: string): string {
  const trimmed = name.trim();
  const isLetter = (ch: string) => /\p{L}/u.test(ch);

  let letters: string[] = [];
  for (const word of trimmed.split(/\s+/)) {
    const c = [...word].find(isLetter);
    if (c !== undefined) {
      letters.push(c);
      if (letters.length === 2) break;
    }
  }
  if (letters.length < 2) {
    letters = [...trimmed].filter(isLetter).slice(0, 2);
  }
  if (letters.length >= 2) {
    return letters.map((c) => c.toUpperCase()).join("");
  }
  return [...graphemes.segment(trimmed)].map((g) => g.segment).slice(0, 2).join("");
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

function validateStatus(status: TaskStatus): void {
  if (!STATUSES.includes(status)) {
    throw new Error(`unknown status ${JSON.stringify(status)}`);
  }
}

function projectRow(p: ProjectRow): ProjectDto {
  return { id: p.id, name: p.name, label: chipLabel(p.name), colorIndex: p.colorIndex };
}

function taskRowCopy(t: TaskRow): TaskDto {
  return structuredClone(t);
}

function orderedColumn(projectId: number, status: TaskStatus): TaskRow[] {
  return tasks
    .filter((t) => t.projectId === projectId && t.status === status)
    .toSorted((a, b) => a.position - b.position || a.id - b.id);
}

function renumber(column: TaskRow[]): void {
  column.forEach((t, i) => {
    t.position = i;
  });
}

export function listProjects(): ProjectDto[] {
  return projects.map(projectRow);
}

export function addProject(name: string): ProjectDto {
  const trimmed = validateName(name);
  // Divergence from the backend's random palette pick: the harness assigns
  // colors round-robin so screenshots are reproducible across runs.
  const project = { id: nextProjectId++, name: trimmed, colorIndex: colorCursor++ % PALETTE_LEN };
  projects.push(project);
  return projectRow(project);
}

export function renameProject(id: number, name: string): ProjectDto {
  const trimmed = validateName(name);
  const project = projects.find((p) => p.id === id);
  if (!project) throw new Error(`project ${id} not found`);
  project.name = trimmed;
  return projectRow(project);
}

export function deleteProject(id: number): void {
  // Mirrors the FK ON DELETE CASCADE: tasks of the project go with it.
  projects = projects.filter((p) => p.id !== id);
  tasks = tasks.filter((t) => t.projectId !== id);
}

export function addTask(
  projectId: number,
  status: TaskStatus,
  title: string,
  description: string,
): TaskDto {
  validateStatus(status);
  const trimmed = validateTitle(title);
  const desc = validateDescription(description);
  const column = orderedColumn(projectId, status);
  const position = column.length === 0 ? 0 : column.at(-1)!.position + 1;
  const task: TaskRow = {
    id: nextTaskId++,
    projectId,
    title: trimmed,
    description: desc,
    status,
    position,
  };
  tasks.push(task);
  return taskRowCopy(task);
}

export function updateTask(id: number, title: string, description: string): TaskDto {
  const trimmed = validateTitle(title);
  const desc = validateDescription(description);
  const task = tasks.find((t) => t.id === id);
  if (!task) throw new Error(`task ${id} not found`);
  task.title = trimmed;
  task.description = desc;
  return taskRowCopy(task);
}

export function deleteTask(id: number): void {
  tasks = tasks.filter((t) => t.id !== id);
}

export function getBoard(projectId: number): BoardDto {
  return {
    backlog: orderedColumn(projectId, "backlog").map(taskRowCopy),
    todo: orderedColumn(projectId, "todo").map(taskRowCopy),
    inProgress: orderedColumn(projectId, "in_progress").map(taskRowCopy),
    done: orderedColumn(projectId, "done").map(taskRowCopy),
  };
}

// Port of tasks.rs::move_task: drop the task from its source column (when the
// status changes), then re-insert into the target column at the clamped index
// excluding itself, renumbering the affected columns 0..n.
export function moveTask(taskId: number, targetStatus: TaskStatus, targetIndex: number): TaskDto {
  validateStatus(targetStatus);
  const task = tasks.find((t) => t.id === taskId);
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
  const todoTasks = tasks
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
  return settings.get(key) ?? null;
}

export function setSetting(key: string, value: string): void {
  settings.set(key, value);
}
