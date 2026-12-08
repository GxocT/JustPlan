# JustPlan

A personal, fully offline planner: a kanban board per project plus a week strip that
surfaces every To-Do task. Single-user, no accounts, no outgoing connections — the
optional MCP server listens on loopback only.

## ✨ Features

- 🗂️ One board per project — Backlog, To-Do, In-Progress, Done; projects are colored chips
  in the rail
- 🤖 MCP v2 server — local agents can manage projects and tasks
  while the app is open; the open board follows their changes live
- ⚙️ Project settings on right-click — rename, recolor, set an image or delete
- 🖱️ Drag & drop tasks
- 📅 Week strip — the next 7 days of To-Do tasks across all projects
- 🌗 Light and dark themes; the first run follows the OS
- 🌍 English and Russian, applied immediately from Settings

## 📁 Data

SQLite, portable by default: `data\planner.db` next to the executable — delete the folder
and the app is a fresh install. Windows only.

Settings → Database points the app at another file, any name, as long as it holds a
JustPlan schema this build understands. The path is stored as `databasePath` in
`planner.config.json` next to the executable, or in the OS app-data directory when that
location is not writable; an unreachable configured file falls back to the default.

## 🤖 Agent access (MCP)

JustPlan can serve an MCP (Model Context Protocol, revision `2026-07-28`) endpoint for
local agents. It is disabled by default. Enable it in **Settings → Agent**, pick a port
(1024–65535, default `47821`) and flip the switch; the endpoint is

```sh
http://127.0.0.1:<port>/mcp
```

OpenCode, from any project:

```sh
opencode mcp add justplan --global --url http://127.0.0.1:47821/mcp
```

Or by hand in `opencode.jsonc`, with the port you picked:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "justplan": {
        "type": "remote",
        "url": "http://127.0.0.1:47821/mcp"
      }
    }
  }
}
```

Some examples of what you can ask an agent to do:

- "Create a project called New Atlantis and set the attached image as its icon."
- "List all projects, find the tasks whose text contains the keyword `wiki` and show
  their titles."
- "Move every task of the New Atlantis project from To-Do to Backlog."

The server binds to loopback only and validates the `Origin` header, so it is never
reachable from other machines — but any local process can call it without authentication.
Point an MCP client at the endpoint and it gets eight tools:

| Tool | What it does |
| --- | --- |
| `project_list` | Lists all projects |
| `project_create` | Creates a project |
| `project_delete` | Deletes a project and its tasks |
| `project_set_avatar` | Sets a project avatar from an image data URL or a local file path |
| `task_list` | Lists one project's tasks by column |
| `task_create` | Creates a task in a column |
| `task_move` | Moves a task to a column at an index |
| `task_delete` | Deletes a task |

Tools advertise titles, result schemas and behavior hints, so an agent reads results
without guessing the payload shape.

Every mutation the agent makes shows up in the open app immediately — the rail, board
and week strip refresh without a restart.

## 🔧 Building

```sh
npm install
npm run tauri build
```

The binary lands in `src-tauri\target\release\justplan.exe`.
