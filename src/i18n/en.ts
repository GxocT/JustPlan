const catalog = {
  "rail.addProject": "Add project",
  "rail.settings": "Settings",
  "rail.themeToggle": "Switch light/dark theme",
  "chip.menu.settings": "Settings",
  "chip.menu.label": (name: string) => `Actions for project ${name}`,
  "column.backlog": "Backlog",
  "column.todo": "To-Do",
  "column.inProgress": "In-Progress",
  "column.done": "Done",
  "column.addTask": "Add task",
  "board.menu.label": "Actions",
  "board.menu.create": "Create task",
  "board.menu.delete": "Delete task",
  "board.agent.copy": "Copy agent prompt",
  "board.agent.dispatch": "Dispatch to OpenCode",
  "board.agent.interrupt": "Interrupt the run",
  "board.agent.menu.label": "Agent actions",
  "board.agent.menu.copy": "Copy",
  "board.agent.menu.execute": "Execute",
  "agent.status.running": "Running",
  "agent.status.waiting": "Waiting for approval",
  "agent.status.succeeded": "Succeeded",
  "agent.status.failed": "Failed",
  "agent.status.interrupted": "Interrupted",
  "agent.approval.title": "Permission request",
  "agent.approval.action": "Action",
  "agent.approval.resources": "Resources",
  "agent.approval.allowOnce": "Allow once",
  "agent.approval.reject": "Reject",
  "empty.title": "No projects yet",
  "empty.hint": "Add your first project with the “+” button at the top of the rail.",
  "week.collapse": "Collapse week strip",
  "week.expand": "Expand week strip",
  "dialog.addProject.title": "New project",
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
  "detail.createTitle": "New task",
  "detail.titleField": "Title",
  "detail.descriptionField": "Description",
  "detail.save": "Save",
  "detail.shortcutHint": "Ctrl + Enter — Save",
  "settings.general.clampEnabled": "Clamp card descriptions",
  "settings.general.clampLines": "Lines",
  "settings.general.clampUnit": (n: string) => `${n} lines`,
  "detail.delete": "Delete task",
  "projectSettings.title": "Project settings",
  "projectSettings.nameLabel": "Name",
  "projectSettings.workdirLabel": "Working directory",
  "projectSettings.workdirChoose": "Choose folder",
  "projectSettings.workdirHint":
    "The folder OpenCode runs dispatched tasks in. Leave empty to disable dispatching for this project.",
  "projectSettings.colorLabel": "Color",
  "projectSettings.imageLabel": "Image",
  "projectSettings.imageChoose": "Choose image",
  "projectSettings.imageRemove": "Remove image",
  "projectSettings.imageError": "That file could not be read as an image.",
  "projectSettings.previewLabel": "Chip preview",
  "projectSettings.delete": "Delete project",
  "projectSettings.saveError": "Could not save the project. Try again.",
  "settings.title": "Settings",
  "settings.sectionsLabel": "Settings sections",
  "settings.section.general": "General",
  "settings.general.language": "Language",
  "settings.language.en": "English",
  "settings.language.ru": "Russian",
  "settings.general.database": "Database",
  "settings.general.currentFile": "Current database file",
  "settings.general.chooseFile": "Choose file",
  "settings.general.load": "Load",
  "settings.general.loading": "Loading…",
  "settings.general.databaseHint":
    "Load opens an existing JustPlan database file. Any file name works; the current data stays unchanged until Load is activated.",
  "settings.general.loadFailed":
    "Could not load that database. The current database is still active.",
  "settings.section.mcp": "Agent",
  "settings.mcp.title": "Agent access (MCP)",
  "settings.mcp.hint":
    "Serves an MCP v2 endpoint for local agents. It listens on this computer only and is never reachable from other machines.",
  "settings.mcp.enable": "Enable MCP server",
  "settings.mcp.port": "Port",
  "settings.mcp.portHint": "Any free port between 1024 and 65535.",
  "settings.mcp.portInvalid": "Enter a whole number from 1024 to 65535.",
  "settings.mcp.endpoint": "Endpoint",
  "settings.mcp.promptLabel": "Agent prompt template",
  "settings.mcp.promptHint":
    "Available placeholders: [task_id], [project_id], [title], [description], [status], [project_name].",
  "settings.mcp.dispatchPromptLabel": "Dispatch prompt template",
  "settings.mcp.dispatchPromptHint":
    "Sent to the agent when you dispatch a task from a card. Available placeholders: [task_id], [project_id], [title], [description], [status], [project_name].",
  "settings.mcp.changeFailed": "The change could not be saved. Try again.",
  "settings.integration.title": "Agent integration",
  "settings.integration.enable": "Enable agent integration",
  "settings.integration.provider": "Provider",
  "settings.integration.providerOpenCode": "OpenCode",
  "settings.integration.connect": "Connect",
  "settings.integration.connected": (version: string) => `Connected (${version})`,
  "settings.integration.testing": "Testing…",
  "settings.integration.off": "Off",
  "settings.integration.reason.notRunning":
    "OpenCode is not running: start OpenCode and try again",
  "settings.integration.reason.invalidRegistration":
    "The OpenCode registration is not valid; restart OpenCode",
  "settings.integration.reason.unreachable": "The service is not reachable",
  "settings.integration.reason.authFailed": "The service rejected the credentials",
  "settings.integration.reason.unsupportedVersion":
    (version: string) => `Unsupported service version: ${version}`,
  "settings.integration.reason.serviceRejected": "The service rejected the request",
} as const;

export type MessageKey = keyof typeof catalog;

type CatalogValue<T> = T extends (...args: never[]) => string
  ? (...args: string[]) => string
  : string;

// The same typed key set with each entry keeping its shape: string keys stay
// strings, interpolation keys stay functions. A missing or extra key is a
// compile error in every catalog.
export type Catalog = {
  [K in MessageKey]: CatalogValue<(typeof catalog)[K]>;
};

export const en: Catalog = catalog;
