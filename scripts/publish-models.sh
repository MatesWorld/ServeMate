#!/usr/bin/env bash
# Publish standalone ServeMate's signed model list. See docs/reference.md for keys.
# TalkMate signs and publishes its own list from its pinned ServeMate commit.
set -euo pipefail
cd "$(dirname "$0")/.."

KEY=${SERVEMATE_CATALOGUE_KEY:-${SERVERMATE_CATALOGUE_KEY:-$HOME/.servemate/catalogue.key}}
PUB=${SERVEMATE_CATALOGUE_PUB:-${SERVERMATE_CATALOGUE_PUB:-$HOME/.servemate/catalogue.pub}}
wrangler() { bun x wrangler@4.176.0 "$@"; }

case "${1:-}" in
  --check) ;;
  "")
    if [ "$(git branch --show-current)" != main ] || [ -n "$(git status --porcelain)" ]; then
      echo "Publish from a clean main after merging the model list." >&2
      exit 1
    fi ;;
  *) echo "Usage: $0 [--check]" >&2; exit 1 ;;
esac
[ -f "$KEY" ] && [ -f "$PUB" ] || { echo "ServeMate signing keys are missing." >&2; exit 1; }
PUBLIC_KEY=$(python3 -c "import base64,sys; print(base64.b64encode(open(sys.argv[1],'rb').read()).decode())" "$PUB")
grep -qF "\"$PUBLIC_KEY\"" src/catalogue_updates.rs || {
  echo "The public key differs from the key in src/catalogue_updates.rs." >&2
  exit 1
}

STAGED=$(mktemp -d)
trap 'rm -rf "$STAGED"' EXIT
LIST="$STAGED/servemate.json"
if [ "${1:-}" != --check ]; then
  : "${CLOUDFLARE_ACCOUNT_ID:?Set the publishing account ID}"
  OBJECT="${SERVEMATE_RELEASE_BUCKET:?Set the release bucket}/models/servemate.json"
  # Only a missing object is a first publication. Never ignore auth or network errors.
  if ! wrangler r2 object get --remote "$OBJECT" --file "$STAGED/live.json" >"$STAGED/get.log" 2>&1; then
    if ! grep -Eiq 'specified key does not exist' "$STAGED/get.log"; then
      echo "Could not check the live model list. Check R2 access before retrying." >&2
      exit 1
    fi
    rm -f "$STAGED/live.json"
  fi
fi

VERSION=$(python3 - "$LIST" "$STAGED/live.json" <<'PY'
import datetime, json, pathlib, sys
def read(path):
    return json.loads(pathlib.Path(path).read_bytes())
new = read("src/catalogue.json")
new["claude_models"] = read("src/text/claude_models.json")
live = read(sys.argv[2]) if pathlib.Path(sys.argv[2]).exists() else {}
if new["version"] <= live.get("version", 0):
    sys.exit("Raise the catalogue version above the published version.")
models = {model["id"]: model for model in new["models"]}
previous = {model["id"]: model for model in live.get("models", [])}
for key, old in previous.items():
    if key not in models or any(old.get(k) != models[key].get(k) for k in ("kind", "family", "file", "sha256", "coreml")):
        sys.exit(f"Keep {key} available for existing users. Give a different download a new ID.")
soonest = (datetime.date.today() + datetime.timedelta(days=30)).isoformat()
for key, model in models.items():
    day = model.get("retires")
    if day and day != previous.get(key, {}).get("retires") and day < soonest:
        sys.exit(f"Give {key} at least 30 days before retirement.")
claude = new["claude_models"]
old_claude = live.get("claude_models")
if old_claude and claude != old_claude and claude["updated"] <= old_claude["updated"]:
    sys.exit("Advance the date in claude_models.json.")
if claude["default"] not in {m["id"] for m in claude["models"]}:
    sys.exit("The default Claude model is missing.")
pathlib.Path(sys.argv[1]).write_bytes(json.dumps(new, indent=2, ensure_ascii=False).encode())
print(new["version"])
PY
)
minisign -S -s "$KEY" -m "$LIST" -x "$LIST.minisig" -t "ServeMate model list version $VERSION"
minisign -V -p "$PUB" -m "$LIST" -x "$LIST.minisig" >/dev/null
python3 -c "import base64,sys; open(sys.argv[2],'wb').write(base64.b64encode(open(sys.argv[1],'rb').read()))" "$LIST.minisig" "$LIST.sig"

if [ "${1:-}" = --check ]; then
  echo "Signed and verified ServeMate model list $VERSION locally."
  exit 0
fi
# Readers between writes reject the mismatched pair and retry.
wrangler r2 object put --remote "$OBJECT.sig" --file "$LIST.sig" --content-type text/plain
wrangler r2 object put --remote "$OBJECT" --file "$LIST" --content-type application/json
echo "Published ServeMate model list $VERSION."
