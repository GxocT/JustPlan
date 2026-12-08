# JustPlan

A personal, fully offline planner: a kanban board per project plus a week strip that
surfaces every To-Do task. Single-user, no accounts, no outgoing connections — the
optional MCP server listens on loopback only.

## ✨ Features

- 🗂️ One board per project — Backlog, To-Do, In-Progress, Done; projects are colored chips
  in the rail
- ⚙️ Project settings on right-click — rename, pick one of 16 colors, set or remove a
  circular project image, or delete the project with confirmation; every change is a draft
  until Save, and Escape or a backdrop click discards it
- 🖼️ Project images are center-cropped and downscaled to a 256×256 WebP before they are
  stored, so the database stays small
- ➕ Tasks are created from the Backlog "+" through a task card — title and description are
  both required, and nothing is created until you press Save
- 🖱️ Drag & drop between and within columns; a preview card follows the pointer and flies
  into its landing slot on drop
- 📅 Week strip: the next 7 days, listing every To-Do task across all projects (weekends
  marked), collapsible, and clicking an entry opens the task
- 🗓️ Zero date semantics on tasks — a task lives in a column, not on a date
- 🌗 Light and dark themes: the first run follows the OS, the rail toggle switches and stores
  your choice
- 🌍 English and Russian — the gear opens Settings, where the language applies immediately
  and is remembered; the week strip and every screen follow the chosen language
- 🤖 Optional MCP v2 server on loopback — local agents can manage projects and tasks
  while the app is open; the open board follows their changes live

## 📁 Data

SQLite, portable by default: the database is `data\planner.db` next to the executable.
Delete the folder and the app is a fresh install. Windows only.

Settings → Database can point the app at another database file. The picker selects a
file, and any file name works — `my plan.sqlite` is as valid as `planner.db`. What matters
is the content: the file must be a SQLite database with the JustPlan schema and a schema
version this build understands. That check runs as soon as you pick the file; until it
passes, Load stays inactive and nothing on disk changes.

The chosen file is stored as `databasePath` in `planner.config.json` next to the
executable. If that location is not writable, the config falls back to the OS app-data
directory; a missing, corrupt or unreachable configured file simply means the portable
default is used.

## 🤖 Agent access (MCP)

JustPlan can serve an MCP (Model Context Protocol, revision `2026-07-28`) endpoint for
local agents. It is disabled by default. Enable it in **Settings → Agent**, pick a port
(1024–65535, default `47821`) and flip the switch; the endpoint is

```
http://127.0.0.1:<port>/mcp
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
