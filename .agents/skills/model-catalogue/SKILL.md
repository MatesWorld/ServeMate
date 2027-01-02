---
name: model-catalogue
description: Rules for editing ServeMate's model catalogue (src/catalogue.json), adding models, or retiring models. Load when editing src/catalogue.json or preparing a model update.
---

# Model Catalogue Rules

- Edit `src/catalogue.json` and raise its `"version"` for any published change. Keep download URLs pinned and verify file sizes and checksums.
- Use `"replaces"` to list older models a new model can replace. Each client chooses its own shortlist and decides how to prompt users about new models. A new recommendation alone must leave a working choice in place.
- Set `"retires"` at least 30 days ahead and keep older downloads available. Standalone ServeMate never prompts, downloads, or changes a selection because a model is new or retired. Keep the defaults available.
- In app-managed mode, online updates can add speech models. Cleanup models require an app release because clients choose prompts by model ID.
