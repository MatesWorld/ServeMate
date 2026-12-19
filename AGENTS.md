# ServeMate

ServeMate runs speech and text models for connected apps. Keep it buildable from this repository alone.

- Rust lives in `src/`. The settings page lives in `web/`. See `docs/reference.md` for the HTTP interface and `docs/apps.md` for app settings.
- Apps describe their settings as data. Keep each app's controls and saved values separate. Model files and provider connections belong to the server.
- Keep existing clients paired. The discovery service, pairing links, handshake strings and version 2 server identifier are part of the protocol.
- ServeMate was called ServerMate. Keep upgrades working: the old `servermate` and `talkmate-server` folders move once, and each `SERVERMATE_*` variable still works (read variables with `config::env`).
- Keep account tokens, private keys, pairing codes and personal requests out of logs, issues and commits.

## Model catalogue

- Edit `src/catalogue.json` and raise its version for a published change. Keep download URLs pinned. Check sizes and checksums.
- Use `replaces` to list the older models a new model can replace. Each client chooses its own shortlist and decides how to ask users about new models. A new recommendation alone must leave a working choice in place.
- Set `retires` at least 30 days ahead. Keep older downloads available. Standalone ServeMate never prompts, downloads or changes a selection because a model is new or retired. Keep the defaults available.
- In app-managed mode, online updates can add speech models. Cleanup models need an app release because clients choose prompts by model ID.

## Checks

Run `cargo fmt --check` and `cargo test --locked`. For settings page changes, run `bun install --frozen-lockfile` and `bun run build` in `web/`. Include the rebuilt `src/page.html` with the change.

Work on a branch and use a pull request. Push or merge only when the repository owner asks.
