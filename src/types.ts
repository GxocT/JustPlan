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
  status: string;
  position: number;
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
