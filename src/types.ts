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
