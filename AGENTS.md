# Repository Guidelines

Rust library workspace for the non-Tauri core of Elytra Launcher. The host application (Tauri/CLI/TUI, kept in a separate repository) injects identity, paths, runtime, and event sink; this repository contains **no binaries, no `main.rs`, and no dev server**.

## Project Overview

Elytra Core provides Minecraft launcher domain logic: version download/assembly, ModLoader installation, task orchestration, accounts, JDK management, persistence, EasyTier co-op, save-map rendering, seed preview, and a TypeScript DTO mirror.

| Crate | Role | Depends on |
|---|---|---|
| `elytra-domain` (`crates/domain`) | Core domain and infrastructure; no Tauri/EasyTier/cubiomes/mca | — |
| `elytra-map` (`crates/map`) | Read-only region parsing and map tile rendering | domain |
| `elytra-seedmap` (`crates/seedmap`) | cubiomes-backed seed/biome/structure preview | domain, map |
| `elytra-online` (`crates/online`) | EasyTier co-op, room codes, Scaffolding protocol | domain |
| `elytra-dto` (`crates/dto`) | Frontend contract mirror; sole `ts-rs` consumer | all four |

Workspace facts: edition 2021, version `0.2.4`, `GPL-3.0-only`, `publish = false`, resolver 2. `elytra-dto` is intentionally **excluded from `default-members`** (`Cargo.toml`), so use `--workspace` when working across crates.

## Architecture & Data Flow

```text
host application (external)
  └─ elytra-domain: host config, persistence, task orchestration, game content
       ├─ downloader  (HTTP transport: multi-source, segmented, hashing, reuse)
       ├─ game        (version, resource, loader, modpack, community, updates)
       ├─ launcher    (args, env checks, process spawn/watch, auto tasks)
       └─ auth / jdk / server_status / tooldl / util
elytra-map      ──depends on──> elytra-domain
elytra-seedmap  ──depends on──> elytra-domain + elytra-map
elytra-online   ──depends on──> elytra-domain
elytra-dto      ──depends on──> all business crates
```

- **Bootstrap order matters.** `logging::init()` → `host::init(Config { identity, paths })` (once per process) → `util::set_handle(tokio::runtime::Handle::current())`. Optional: `persist::set_recovery_hook(...)` and `game::version::watch::init_with_sink(...)`.
- **No DI container.** Injection uses process-wide configuration (`host::config()`), `EventSink`, runtime handle, and explicit function parameters.
- **Task flow:** host calls `task::spawn_download` / `spawn_install_jdk` / `spawn_task_with_sink` → `TaskManager::create` registers an in-memory handle and writes a `running` SQLite snapshot (`tasks.db`) → `task::runner::run_task` orchestrates downloader and `game::loader::install_loader` → progress/events go through `EventSink` → `TaskManager::{pause,cancel,fail,remove}` persist terminal state. Crash-residual `running` rows become `interrupted` on first DB access.
- **Launch flow:** `launcher::env` validates version/assets/libraries/JDK → `launcher::args::build_launch_command` builds argv → `launcher::process::spawn_and_watch` starts Java, drains logs, detects window/crash, and runs auto tasks at `pre_launch`/`on_crash`/`post_exit`. Launch cancellation is generation-based (`begin_launch` / `request_cancel`).
- **Online/map flow:** `elytra-online` owns a process singleton service state; host/guest start an EasyTier session, Scaffolding info server, game-port discovery, and MC LAN advertisement, emitting `online-state`. `elytra-map`/`elytra-seedmap` parse regions or cubiomes data and write PNG tiles through the shared `elytra_map::tile_cache`; map previews also read player last positions (`players::load_players`).
- **Event flow:** event names are constants in `crates/domain/src/events.rs`. `DispatchSink` enqueues O(1) to a named `task-progress-emit` thread; high-frequency `(event, task_id)` frames are coalesced, while low-frequency events stay FIFO. Terminal/decision events must not be coalesced.
- **Persistence:** `Settings.toml` is section-based TOML with typed structs under `crates/domain/src/config/`; `persist::config` serializes read-modify-write with a global mutex, caches parsed TOML by `(len, mtime)`, and writes atomically via temp file + rename. Secrets live in `secrets.bin` plus platform keychain; task snapshots in `tasks.db`; no migration framework (`CREATE TABLE IF NOT EXISTS`).
- **DTO contract:** every serializable type exposed to the frontend needs a mirror in `elytra-dto` with `#[derive(TS)]` and `#[ts(export_to = "...")]`. `dto::export_all()` exports through `TS_RS_EXPORT_DIR`; `crates/dto/tests/shape.rs` guards JSON drift.
- **Process singletons:** `TaskManager`, online service, tooldl registry, version watcher, and host config are process-global (`OnceLock`/`LazyLock`). Tests and hosts must not initialize them twice.

## Key Directories

| Path | Purpose |
|---|---|
| `crates/domain/src/task/` | Task registry, spawn, runner, progress, SQLite snapshots, modpack/JDK tasks |
| `crates/domain/src/downloader/` | HTTP fetcher, redirects, segmented ranges, hashes, path locks, progress, proxies |
| `crates/domain/src/game/version/` | Version manifest/JSON models, installed version dirs, upgrade, watcher |
| `crates/domain/src/game/loader/` | Fabric/Quilt/Forge/NeoForge/OptiFine installers and processors |
| `crates/domain/src/game/resource/` | Asset indexes/objects, libraries, native extraction and rules |
| `crates/domain/src/game/community/` | Modrinth/CurseForge APIs, dependencies, translations, wiki entries |
| `crates/domain/src/game/modpack/` | Modpack detection, parsing, install planning, export |
| `crates/domain/src/game/updates/` | Local mod scanning, hash identification, update checks |
| `crates/domain/src/launcher/` | Launch command/env/process, auto tasks (`pre_launch`, `on_crash`, `post_exit`) |
| `crates/domain/src/persist/` | `Settings.toml` sections, file IO, encrypted secrets, per-instance config |
| `crates/domain/src/auth/`, `jdk/`, `tooldl/`, `server_status/` | Accounts, Java discovery/install, toolbox downloader, server pings |
| `crates/map/src/` | Region IO, chunk parsing, map rendering, biome search, player last positions, PNG tile cache |
| `crates/seedmap/src/` | cubiomes FFI, version families, seed parsing, tiles, cache |
| `crates/seedmap/vendor/cubiomes/` | Vendored C sources compiled by `build.rs` |
| `crates/online/src/` | EasyTier session, host/guest coordination, MC discovery/advertisement |
| `crates/online/src/scaffold/` | Room codes, TCP frame codec, info server, profiles |
| `crates/dto/src/` | TypeScript contract mirrors grouped by domain |
| `crates/*/tests/` | Integration and diagnostics targets |

## Development Commands

```bash
mise install                                  # protoc 36 from mise.toml
rustup toolchain install 1.100.1 -c clippy -c rustfmt  # CI-pinned lint/format toolchain
cargo build --workspace                       # full workspace
cargo build -p elytra-domain                  # core only; no 7z/libclang/clang-cl needed

cargo fmt --all --check                       # CI format gate
cargo fmt --all                               # apply formatting
cargo +1.100.1 clippy --workspace -- -D warnings  # CI lint gate (version-sensitive)
cargo +1.99.0 check --workspace               # MSRV gate

cargo test --workspace --lib -- --test-threads=1       # CI unit-test gate
cargo test --workspace -- --test-threads=1             # README full run (includes integration)
cargo test -p elytra-domain --test tool_download       # CI integration gate
cargo test -p elytra-dto --test shape                  # DTO contract drift
```

Focused/expensive runs:

```bash
cargo test -p elytra-domain --test host_init
cargo test -p elytra-online --test online_diag -- --nocapture --test-threads=1
cargo test -p elytra-domain --test tool_download real_network_segmented_download -- --ignored --nocapture
cargo test -p elytra-domain --test e2e_download -- --ignored --nocapture
JAVA_HOME=<jdk> cargo test -p elytra-domain --lib -- --ignored --test-threads=1 matrix --nocapture
```

TypeScript bindings are generated **in the Elytra app repository**, not here:

```bash
# inside the app's src-tauri/
cargo run --bin gen_ts --features gen-ts
```

## Code Conventions & Common Patterns

- **Formatting:** project `rustfmt` defaults, 4-space indentation, `max_width = 100` (`rustfmt.toml`). Do not switch to tabs. Clippy MSRV is `1.99`; `dbg!` is allowed in tests only.
- **Naming:** standard Rust (`PascalCase` types, `snake_case` functions/vars, `SCREAMING_SNAKE_CASE` constants). Comments, module docs, error text, and commit subjects are Chinese; identifiers and i18n keys are English.
- **Module style:** every file starts with a `//!` responsibility comment. `mod.rs` declares implementation submodules privately and re-exports the public surface (`pub use ...`). Follow `task/mod.rs`, `game/modpack/mod.rs`, and `util/mod.rs`.
- **Errors:** use `crate::error::CoreError` at domain boundaries. Never break its `Display` protocol: first line `@i18n:<key>?k=v`, second line Chinese fallback, then technical details. Build errors with `bail_key!`, `err_keyed!`, `common_err_ctx_key!`, and `keyed_msg!` from `macros.rs`. Lower layers may use focused enums (`PersistError`, `FetchError`).
- **Async/concurrency:** use `tokio` and `util::{spawn, spawn_blocking, block_on}` rather than creating nested runtimes. `util::block_on` already uses `block_in_place` under a multi-thread runtime. Use `parking_lot::{Mutex, RwLock}` for short sync critical sections and `tokio::sync::Mutex` for async state such as the online singleton. Never hold a progress lock while emitting an event.
- **Cancellation:** cooperative `Arc<AtomicBool>` checked in download/task loops; child processes are killed by the owning task. Do not introduce detached work that ignores the cancel flag.
- **Config/serde:** add a section constant in `constants.rs`, a typed struct under `config/`, and a generated accessor pair in `persist/accessors.rs` via `section_accessors!`. Use `#[serde(default)]` for backward compatibility. Frontend-facing enums use `camelCase`/`lowercase` renames as already defined; status enums serialize lowercase.
- **Events:** add names to `events.rs`; the frontend mirror is handwritten in the app at `src/store/events.ts` and must be updated in the same change. Keep low-frequency or terminal events out of the coalescing path.
- **Downloads:** route all transport through `downloader`; resource-specific logic belongs in `game`. Preserve hash verification, path locks, and reuse behavior.
- **Commits:** Conventional Commits with Chinese descriptions, e.g. `fix(core): 创建任务库目录并将日志迁入 core`.

## Important Files

- Bootstrap/contract: `crates/domain/src/lib.rs`, `host.rs`, `logging.rs`, `error.rs`, `macros.rs`, `events.rs`, `util/rt.rs`, `util/dirs.rs`.
- Task/download: `task/spawn.rs`, `task/runner.rs`, `task/manager.rs`, `task/store.rs`, `task/emit.rs`, `task/progress.rs`, `downloader/fetcher/core.rs`, `downloader/segmented.rs`.
- Game assembly: `game/loader/dispatch.rs`, `game/version/meta.rs`, `game/modpack/plan.rs`, `game/resource/mod.rs`.
- Launch/auth/JDK: `launcher/args.rs`, `launcher/env.rs`, `launcher/process.rs`, `launcher/auto_tasks/runner.rs`, `auth/mod.rs`, `jdk/config.rs`.
- Persistence: `persist/config.rs`, `persist/store.rs`, `persist/accessors.rs`, `persist/secrets.rs`.
- Other crates: `crates/map/src/region_io.rs`, `render.rs`, `players.rs`; `crates/seedmap/src/ffi.rs`, `tile.rs`, `build.rs`; `crates/online/src/service.rs`, `session.rs`; `crates/dto/src/lib.rs`, `crates/dto/tests/shape.rs`.
- Tooling/CI: `Cargo.toml`, `mise.toml`, `rustfmt.toml`, `clippy.toml`, `.cargo/config.toml`, `.github/workflows/ci.yml`.

## Runtime/Tooling Preferences

- **Toolchain:** Rust `1.99` is the MSRV (`rust-version` in `[workspace.package]`, inherited by every crate). `protoc 36` is pinned by `mise.toml`. CI pins Rust `1.100.1` for fmt/clippy/tests and `1.99.0` for the separate MSRV `cargo check` job. No `rust-toolchain.toml`; local stable ≥1.99 is allowed, but use 1.100.1 for the clippy gate because lint output is version-sensitive. Workspace uses Cargo only — no npm/pnpm, Makefile, justfile, Taskfile, Docker, or shell/Python scripts.
- **System prerequisites:** full workspace build needs `7z` and `libclang` (EasyTier); Windows MSVC additionally needs LLVM `clang-cl` for vendored cubiomes. CI sets `LIBCLANG_PATH=C:\Program Files\LLVM\bin` on Windows. `cargo build -p elytra-domain` avoids all of these.
- **ts-rs output:** default `TS_RS_EXPORT_DIR=target/ts-bindings` from `.cargo/config.toml`; the app's `src-tauri/.cargo/config.toml` overrides it.
- **Config/data paths** (`util::dirs`): `%APPDATA%\Elytra`, `~/Library/Application Support/Elytra`, `$XDG_DATA_HOME/Elytra` (fallback `~/.local/share/Elytra`). Dev and `cargo test` processes running under `target/{debug,release}` use an exe-adjacent `Elytra/` directory for isolation. Files include `Settings.toml`, `secrets.bin`, `tasks.db`, `launcher.log`, and `mapcache/`.
- **Game directory defaults:** in production, Windows uses a portable exe-adjacent directory unless under Program Files; macOS/Linux return no default. Dev/test runs use the exe directory. Uninstallers must preserve an in-install game directory.
- **Consumption:** the application repository depends on this workspace via git tag, so keep the public API and DTO types stable.

## Testing & QA

- **Frameworks:** built-in `#[test]` and `#[tokio::test]`; `tempfile` is the only dev-dependency (domain/map). No mock, snapshot, property-test, benchmark, or coverage crates are configured.
- **Layout:** unit tests are inline `#[cfg(test)] mod tests` at the bottom of source files (~120 files). Integration targets live in `crates/<crate>/tests/`: `host_init`, `client_jar_priority`, `tool_download`, `e2e_download`, `game_dir_watch`, `online_diag`, and `shape`. `crates/map/src/test_support.rs` builds synthetic region fixtures.
- **CI gates** (`.github/workflows/ci.yml`, three jobs): Linux and Windows use pinned Rust `1.100.1` for `cargo fmt --all --check` (Linux), `cargo clippy --workspace -- -D warnings`, `cargo test --workspace --lib -- --test-threads=1`, `cargo test -p elytra-dto --test shape`, and `cargo test -p elytra-domain --test tool_download`; the separate `msrv` job runs `cargo check --workspace` on `1.99.0`.
- **Serial execution is required** for global-state tests: task manager, tooldl registry, host init, and version watcher are process singletons. Use `--test-threads=1`, and a local `static TEST_LOCK` when a target touches shared state.
- **Inject `EventSink` instead of IPC.** Tests define recording sinks (`Arc<Mutex<Vec<...>>>`) or mpsc recorders; production code must not depend on Tauri types.
- **Network/Java tier:** real API, CDN, EasyTier, and loader-matrix tests are `#[ignore]` with a reason (e.g. `#[ignore = "真实网络"]`). Run them explicitly with `--ignored`. CI does **not** run `host_init`, `client_jar_priority`, `game_dir_watch`, `online_diag`, `e2e_download`, or ignored loader matrices.
- **Assertions:** std `assert!`/`assert_eq!`/`assert_ne!` with Chinese messages that include the actual value. Poll with timeouts instead of fixed sleeps.
- **Coverage:** none configured; the CI command set above is the quality bar. For a scoped change, run the touched crate's tests plus `cargo fmt --all --check` and `cargo +1.100.1 clippy --workspace -- -D warnings`.
