# Changelog

## 0.1.4

- Report the real Windows startup state: a Run entry can stay registered while Task Manager or Settings blocks it, so the toggle now shows `blocked` instead of a false "on", and switching it on clears the block again.
- Keep the scheduled-message status (next check, last result, reason) always visible instead of hiding it behind the collapsed editor.
- Retry a failed quota probe inside the same five-hour slot (up to twelve tries, five minutes apart) instead of skipping the slot and waiting for the next one.
- Add a Windows CI workflow that runs fmt, clippy, tests and UI checks, then builds the NSIS installer.

## 0.1.3

- Added opt-in Windows `plus-workers` Cargo feature (`--features plus-workers`) for local-only, independent background Plus task dispatch without affecting the default desktop build.
- Kept temporary auth strictly in memory via stdio `app-server` sessions, with fail-closed 98% quota gating, stale/missing window checks, and single-attempt batch deduplication.
- Distinguished safe static error codes (`binding_missing`, `account_unavailable`, `auth_expired`, `reauth_due`, `duplicate_batch`, `session_changed`) without leaking raw errors or credentials.
- Expanded input secret filtering and `.gitignore` defense-in-depth (`pair.json`, `*.once`).
- Added Windows lightweight tray startup improvements.
