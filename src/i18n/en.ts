const catalog = {
  "rail.addProject": "Add project",
  "rail.settings": "Settings",
  "rail.themeToggle": "Switch light/dark theme",
  "chip.menu.rename": "Rename",
  "chip.menu.delete": "Delete",
  "chip.menu.label": (name: string) => `Actions for project ${name}`,
  "column.backlog": "Backlog",
  "column.todo": "To-Do",
  "column.inProgress": "In-Progress",
  "column.done": "Done",
  "column.addTask": "Add task",
  "column.quickAdd.placeholder": "Task title",
  "empty.title": "No projects yet",
  "empty.hint": "Add your first project with the “+” button at the top of the rail.",
  "week.collapse": "Collapse week strip",
  "week.expand": "Expand week strip",
  "dialog.addProject.title": "New project",
  "dialog.renameProject.title": "Rename project",
  "dialog.name.placeholder": "Project name",
  "dialog.action.save": "Save",
  "dialog.action.cancel": "Cancel",
  "dialog.name.tooShort": "The name needs at least two characters.",
  "dialog.deleteProject.title": "Delete project?",
  "dialog.deleteProject.body": "This permanently deletes the project, its board and all of its tasks.",
  "dialog.deleteProject.confirm": "Delete project",
  "dialog.deleteTask.title": "Delete task?",
  "dialog.deleteTask.body": "This permanently deletes the task from its board and from the week strip.",
  "dialog.deleteTask.confirm": "Delete task",
  "detail.titleField": "Title",
  "detail.descriptionField": "Description",
  "detail.save": "Save",
  "detail.delete": "Delete task",
  "detail.close": "Close",
  "detail.titleRequired": "The title must not be empty.",
} as const;

export type MessageKey = keyof typeof catalog;

export function t(key: MessageKey, ...args: string[]): string {
  const entry = catalog[key];
  return typeof entry === "function" ? entry(args[0] ?? "") : entry;
}

// BCP-47 locale of the active UI language; drives date formatting.
export const locale = "en-GB";
