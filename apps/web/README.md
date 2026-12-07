# CamDeck Fork web UI (`apps/web`)

Vue 3 + TypeScript + Vite UI for the CamDeck Fork desktop app. It is served by the Rust
loopback server in the Tauri shell; in a plain browser (Vite dev / screenshot harness) the
same client talks to the loopback mock backend that implements the identical
`POST /api/ipc` contract.

```powershell
npm install
npm run dev        # http://127.0.0.1:5173 with the mock backend
npm run typecheck  # vue-tsc --noEmit
npm run test       # vitest component/behaviour + IPC contract tests
npm run build      # dist/ served by the shell and the screenshot harness
```

Design notes: `docs/ui/design.md` (renderer→core channel, origin strategy, state model,
keyboard map, accessibility, C08 hand-off). Screenshots:
`node scripts/ui/c07_screenshots.mjs` (headless Edge + mock backend; evidence outside the
repo and gitignored).

No remote resources: system fonts only, inline SVG icons, no CDN, no telemetry, no real
account. The demo badge is shown whenever the data source is synthetic.
