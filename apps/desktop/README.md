# CamDeck Fork desktop shell (`apps/desktop`)

Tauri 2 host for the CamDeck Fork web UI. The shell serves the built UI **and** the typed
control API from an in-process loopback HTTP server (`127.0.0.1:<ephemeral>`), because the
engine's loopback middleware rejects the bundled `tauri://` / `http://tauri.localhost`
origins (ADR-0004 §3.8, measured in C03). The page never calls Tauri IPC; see
`docs/ui/design.md` §2 for the C04 review finding and the same-origin control channel.

## Build / run

```powershell
# from the repository root
npm --prefix apps/web install
py -3 scripts/ui/make_icon.py        # generated icon (gitignored)
npm --prefix apps/web run build      # required: tauri.conf frontendDist = ../../web/dist
cd apps/desktop/src-tauri
cargo build --features mock-backend  # synthetic UI preview (never a release feature)
cargo run   --features mock-backend
```

The shell logs its frozen origin at startup:

```
camdeck-desktop: ui origin=http://127.0.0.1:<port> allocation=Ephemeral
camdeck-desktop: data_source=Mock channel=mock-preview
```

`CAMDECK_UI_PORT=<port>` pins the origin for deterministic development/CI runs; an
unavailable fixed port fails startup instead of silently changing the origin.

## Tests

```powershell
cargo test --features mock-backend     # needs apps/web/dist to exist for generate_context!
cargo test --lib --features mock-backend  # faster; no frontend bundle needed
```

The IPC contract fixture is generated/checked by `tests/ipc_contract.rs`:

```powershell
$env:UPDATE_IPC_FIXTURES='1'; cargo test --test ipc_contract --features mock-backend
```

See `docs/ui/design.md` for the command table, validation rules, origin/port allocation,
CSP and the C08 hand-off. Nothing in this directory is release-approved; C07 is a UI
implementation task (the player lands in C08).
