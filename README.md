# Time Planner

A personal, fully offline time planner: a kanban board per project plus a week strip that
surfaces every To-Do task. Single-user, no accounts, no network.

## ✨ Features

- 🗂️ One board per project — Backlog, To-Do, In-Progress, Done; projects are colored chips
  with a two-letter label, renamed or deleted with confirmation
- ➕ Tasks are created from the Backlog "+" through a task card — title and description are
  both required, and nothing is created until you press Save
- 🖱️ Drag & drop between and within columns; a preview card follows the pointer and flies
  into its landing slot on drop
- 📅 Week strip: the next 7 days, listing every To-Do task across all projects (weekends
  marked), collapsible, and clicking an entry opens the task
- 🗓️ Zero date semantics on tasks — a task lives in a column, not on a date
- 🌗 Light and dark themes: the first run follows the OS, the rail toggle switches and stores
  your choice

## 📁 Data

SQLite, portable: the database is `data\planner.db` next to the executable. Delete the
folder and the app is a fresh install. Windows only.

## 🔧 Building

```sh
npm install
npm run tauri build
```

The binary lands in `src-tauri\target\release\time-planner.exe`.
