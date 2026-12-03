import { invoke } from "@tauri-apps/api/core";
import type { BoardDto, ProjectDto, TaskDto, TaskStatus, WeekViewDto } from "./types";

export const SETTINGS_KEYS = {
  weekCollapsed: "week_collapsed",
  lastActiveProject: "last_active_project",
  theme: "theme",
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
  renameProject: (id: number, name: string) =>
    hasTauriIpc
      ? invoke<ProjectDto>("rename_project", { id, name })
      : (mock(m => m.renameProject(id, name)) as Promise<ProjectDto>),
  deleteProject: (id: number) =>
    hasTauriIpc
      ? invoke<void>("delete_project", { id })
      : (mock(m => m.deleteProject(id)) as Promise<void>),
  addTask: (projectId: number, status: TaskStatus, title: string, description: string) =>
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
  moveTask: (taskId: number, targetStatus: TaskStatus, targetIndex: number) =>
    hasTauriIpc
      ? invoke<TaskDto>("move_task", { taskId, targetStatus, targetIndex })
      : (mock(m => m.moveTask(taskId, targetStatus, targetIndex)) as Promise<TaskDto>),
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
};
