# JustPlan

A personal, fully offline planner: a kanban board per project plus a week strip that
surfaces every To-Do task. Single-user, no accounts, no network.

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

## 📁 Data

SQLite, portable by default: the database is `data\planner.db` next to the executable.
Delete the folder and the app is a fresh install. Windows only.

Settings → Database can point the app at another directory that contains a `planner.db`.
The directory is validated before Load is enabled; loading a different database keeps the
current data untouched until Load is activated.

The chosen directory is stored in `planner.config.json` next to the executable. If that
location is not writable, the config falls back to the OS app-data directory; a missing or
corrupt config simply means the portable default is used.

## 🔧 Building

```sh
npm install
npm run tauri build
```

The binary lands in `src-tauri\target\release\justplan.exe`.
