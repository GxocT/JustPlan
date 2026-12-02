import { invoke } from "@tauri-apps/api/core";
import type { BoardDto, ProjectDto, TaskDto, TaskStatus, WeekViewDto } from "./types";

export const SETTINGS_KEYS = {
  weekCollapsed: "week_collapsed",
  lastActiveProject: "last_active_project",
  theme: "theme",
} as const;

// Typed wrappers over the Rust commands; every rule lives backend-side.
export const api = {
  listProjects: () => invoke<ProjectDto[]>("list_projects"),
  addProject: (name: string) => invoke<ProjectDto>("add_project", { name }),
  renameProject: (id: number, name: string) => invoke<ProjectDto>("rename_project", { id, name }),
  deleteProject: (id: number) => invoke<void>("delete_project", { id }),
  addTask: (projectId: number, status: TaskStatus, title: string) =>
    invoke<TaskDto>("add_task", { projectId, status, title }),
  updateTask: (id: number, title: string, description: string | null) =>
    invoke<TaskDto>("update_task", { id, title, description }),
  deleteTask: (id: number) => invoke<void>("delete_task", { id }),
  getBoard: (projectId: number) => invoke<BoardDto>("get_board", { projectId }),
  moveTask: (taskId: number, targetStatus: TaskStatus, targetIndex: number) =>
    invoke<TaskDto>("move_task", { taskId, targetStatus, targetIndex }),
  getWeekView: () => invoke<WeekViewDto>("get_week_view"),
  getSetting: (key: string) => invoke<string | null>("get_setting", { key }),
  setSetting: (key: string, value: string) => invoke<void>("set_setting", { key, value }),
};
