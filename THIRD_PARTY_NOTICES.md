# Third-Party Notices

`CapySwitch-Plus` is released under the MIT License (see `LICENSE`).

## Inherited / Reference MIT Projects

- **CodexAuth Switch 0.2.8** (`GboyCode/CodexAuth`, commit `dca5ac29ffddba12e46e35a107f041bfe8f6dcba`)
  - License: MIT (`Copyright (c) 2026 GboyCode`)
  - Scope: Base desktop shell, account vault, quota viewer, and UI.
  - Note: Later versions of `GboyCode/CodexAuth` adopted `MITNC-1.1` (source-available). No `MITNC-1.1` code from newer commits is copied or incorporated into this repository.

- **MindMux** (`bloodarea/MindMux`)
  - License: MIT (`Copyright (c) 2026 MultiOpen contributors`)
  - Scope: Architecture patterns adapted into native Rust in `src-tauri/src/adapter.rs`, `src-tauri/src/isolation.rs`, and `src-tauri/src/updater_atomic.rs` (provider-agnostic adapter contract, dual-root write verification, exact launch-script readback check, and SHA-256 atomic swap with rollback). No Python bridge code is bundled.

- **tandem-chatgpt-desktop** (`jiahaozhang2025/tandem-chatgpt-desktop`)
  - License: MIT (`Copyright (c) 2026 Jiahao Zhang`)
  - Scope: Dual data-root isolation concept (`CODEX_HOME` + Chromium user data directory).
