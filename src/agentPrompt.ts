import type { TaskDto } from "./types";

// Known placeholder keys of the dispatch prompt; bracketed text outside this
// set is copied literally.
const AGENT_PLACEHOLDER = /\[(task_id|project_id|title|description|status|project_name)\]/g;

// Renders the dispatch prompt from a phase contract: every known key is
// replaced with the task's or project's field value, and a missing description
// substitutes an empty string. `[status]` renders the stored status key, never
// a localized column label: the prompt is user data, so the interface language
// never enters it.
export function renderAgentPrompt(
  contract: string,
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
  return contract.replaceAll(AGENT_PLACEHOLDER, (match) => values[match]);
}