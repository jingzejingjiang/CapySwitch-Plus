# Changelog

## 0.1.3

- Added opt-in Windows `plus-workers` Cargo feature (`--features plus-workers`) for local-only, independent background Plus task dispatch without affecting the default desktop build.
- Kept temporary auth strictly in memory via stdio `app-server` sessions, with fail-closed 98% quota gating, stale/missing window checks, and single-attempt batch deduplication.
- Distinguished safe static error codes (`binding_missing`, `account_unavailable`, `auth_expired`, `reauth_due`, `duplicate_batch`, `session_changed`) without leaking raw errors or credentials.
- Expanded input secret filtering and `.gitignore` defense-in-depth (`pair.json`, `*.once`).
- Added Windows lightweight tray startup improvements.
