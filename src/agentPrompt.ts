import type { TaskDto } from "./types";

// Known placeholder keys of the agent prompt template; bracketed text outside
// this set is copied literally.
const AGENT_PLACEHOLDER = /\[(task_id|project_id|title|description|status|project_name)\]/g;

// Renders the agent command for one task: every known key is replaced with the
// task's or project's value, a missing description substitutes an empty string,
// and an empty template falls back to the caller's built-in default — the copy
// and dispatch templates each carry their own. `[status]` renders the stored
// status key, never a localized column label: the command is user data, so the
// interface language never enters it. One rendering rule for every template.
export function renderAgentPrompt(
  template: string,
  defaultTemplate: string,
  task: TaskDto,
  projectName: string,
): string {
  const values: Record<string, string> = {
    "[task_id]": String(task.id),
    "[project_id]": String(task.projectId),
    "[title]": task.title,
    "[description]": task.description ?? "",
    "[status]": task.status,
    "[project_name]": projectName,
  };
  const source = template === "" ? defaultTemplate : template;
  return source.replaceAll(AGENT_PLACEHOLDER, (match) => values[match]);
}