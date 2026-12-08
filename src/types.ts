export type TaskStatus = "backlog" | "todo" | "in_progress" | "done";

export interface ProjectDto {
  id: number;
  name: string;
  label: string;
  colorIndex: number;
  iconImage: string | null;
}

export interface TaskDto {
  id: number;
  projectId: number;
  title: string;
  description: string | null;
  status: TaskStatus;
  position: number;
}

export interface BoardDto {
  backlog: TaskDto[];
  todo: TaskDto[];
  inProgress: TaskDto[];
  done: TaskDto[];
}

export interface WeekTaskDto {
  id: number;
  projectId: number;
  title: string;
}

export interface DayColumnDto {
  date: string;
  tasks: WeekTaskDto[];
}

export interface WeekViewDto {
  days: DayColumnDto[];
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
  enabled: boolean;
  port: number;
  running: boolean;
  endpoint: string;
  error: string | null;
}
