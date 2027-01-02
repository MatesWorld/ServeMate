# ServeMate

ServeMate runs speech and text models for connected apps. Keep it buildable from this repository alone.

## Architecture and contracts

- Rust lives in `src/`. The settings page lives in `web/`. See `docs/reference.md` for the HTTP interface and `docs/apps.md` for app settings.
- Apps describe their settings as data. Keep each app's controls and saved values separate. Model files and provider connections belong to the server.
- Keep existing clients paired. The discovery service, pairing links, handshake strings, and version 2 server identifier are part of the protocol.
- ServeMate was called ServerMate. Keep upgrades working: the old `servermate` and `talkmate-server` folders move once, and each `SERVERMATE_*` variable still works (read variables with `config::env`).
- Keep account tokens, private keys, pairing codes, and personal requests out of logs, issues, and commits.
- For model catalogue edits (`src/catalogue.json`), read `.agents/skills/model-catalogue/SKILL.md`.
- If a doc conflicts with active code, trust the active implementation and update the doc in the same PR.

## UI and wording (`web/`)

- Fix the cause before adding UI. Do not add subtitles, helper text, warnings, or obvious privacy disclaimers beneath headings, labels, cards, or settings by default. Only add supporting copy when asked or when it prevents a real mistake, and never restate the heading.

## Testing and checks

- Default to no new test, including for bug fixes: prove the change by running the server or settings page. Add or extend a test only for realistic, costly regressions (protocol compatibility, upgrades, model or provider handling, secret redaction). Never pin UI wording.
- Run `cargo fmt --check` and `cargo test --locked`. For settings page changes, run `bun install --frozen-lockfile` and `bun run build` in `web/`, and include the rebuilt `src/page.html`.

## Code comments

- Comment only a non-obvious *why* or external constraint the code cannot show (1–4 lines). Never narrate obvious code, and remove stale comments on lines you touch.

## Changes

- Work on a branch and use a pull request. Push or merge only when the repository owner asks.
