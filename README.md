# JustPlan

A personal, fully offline planner: a kanban board per project plus a week strip that
surfaces every To-Do task. Single-user, no accounts, no outgoing connections. The planner
is a client (`justplan.exe`) plus a server (`justplan-server.exe`): the server owns the
database and serves the MCP endpoint on loopback only, behind a bearer token.

## ✨ Features

- 🗂️ One board per project — Backlog, To-Do, In-Progress, Done; projects are colored chips
  in the rail
- 🤖 MCP v2 server — local agents manage projects and tasks, even while the app is closed
  when the server runs as a service; the open board follows their changes live
- 🖥️ Two deployment modes — portable (the default) or a Windows service that starts at
  boot; switch them in Settings → Server
- ⚙️ Project settings on right-click — rename, recolor, set an image or delete
- 🖱️ Drag & drop tasks
- 📅 Week strip — the next 7 days of To-Do tasks across all projects
- 🌗 Light and dark themes; the first run follows the OS
- 🌍 English and Russian, applied immediately from Settings

## 📁 Data

SQLite, owned by the server: portable by default, `data\planner.db` next to the
executables — delete the folder and the app is a fresh install. In Windows service mode
the data lives in `%ProgramData%\JustPlan` instead. Windows only.

`planner.config.json` — next to the executables, or in `%ProgramData%\JustPlan` in
service mode — keeps the server's token, port and database path. The MCP endpoint and
the client API share that port (default `47821`).

## 🤖 Agent access (MCP)

JustPlan serves an MCP (Model Context Protocol, revision `2026-07-28`) endpoint for local
agents. The server always serves it — there is no switch and no port control; Settings →
Agent shows the endpoint and whether the server is running. The port comes from
`planner.config.json` (default `47821`):

```sh
http://127.0.0.1:47821/mcp
```

Every request must carry the server's token — the `token` field of `planner.config.json`
— or it gets `401`. Only the liveness probe (`/api/health`) is exempt.

OpenCode, from any project:

```sh
opencode mcp add justplan --global --url http://127.0.0.1:47821/mcp --header 'Authorization=Bearer <token>'
```

Or by hand in `opencode.jsonc`, with the token from `planner.config.json`:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "justplan": {
        "type": "remote",
        "url": "http://127.0.0.1:47821/mcp",
        "oauth": false,
        "headers": { "Authorization": "Bearer <token>" }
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
reachable from other machines, and the token keeps other local processes out. Point an
MCP client at the endpoint and it gets eight tools:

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

Two binaries land in `src-tauri\target\release\`: `justplan.exe` and
`justplan-server.exe` — they ship together, in one folder.