#!/usr/bin/env bash
# Publishes a finished release to the public releases repository, where the
# installed apps look for updates (and people download installers).
#
#   scripts/publish-release.sh v0.2.0
#
# The "Build installers" workflow must have finished for that tag. This
# script then, on this computer:
#   1. downloads the release's files from the private repository;
#   2. signs the four update files with the update key, which never leaves
#      this computer (~/.tauri/sharere-updater.key; its password is in the
#      Keychain, item "sharere-updater-key-password");
#   3. writes latest.json, the list the apps check;
#   4. publishes everything to the public repository.
set -euo pipefail

SOURCE=Shades3101/Sharere
PUBLIC=Shades3101/sharere-releases
KEY="${SHARERE_UPDATE_KEY:-$HOME/.tauri/sharere-updater.key}"
PASSWORD_FILE="${SHARERE_UPDATE_KEY_PASSWORD_FILE:-$HOME/.tauri/sharere-updater.password}"

tag="${1:?usage: $0 vX.Y.Z}"
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "not a version tag: $tag"; exit 1; }
[ -f "$KEY" ] || { echo "update key not found ($KEY)"; exit 1; }

# The key's password: from the macOS Keychain (see README, "Releases and
# updates"); a plain password file only if the Keychain doesn't have it.
# Never printed.
key_password() {
  local pw
  if command -v security >/dev/null \
    && pw="$(security find-generic-password -s sharere-updater-key-password -a sharere -w 2>/dev/null)" \
    && [ -n "$pw" ]; then
    printf '%s' "$pw"
    return
  fi
  [ -f "$PASSWORD_FILE" ] || {
    echo "update key password not found: add it to the Keychain:" >&2
    echo "  security add-generic-password -s sharere-updater-key-password -a sharere -w" >&2
    return 1
  }
  echo "warning: reading the update key password from $PASSWORD_FILE." >&2
  echo "  Add it to the Keychain (security add-generic-password -s sharere-updater-key-password -a sharere -w)," >&2
  echo "  then delete that file: a password stored next to the key doesn't protect it." >&2
  cat "$PASSWORD_FILE"
}
password="$(key_password)" || exit 1
here="$(cd "$(dirname "$0")" && pwd)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
files="$work/files"

gh release download "$tag" --repo "$SOURCE" --dir "$files"
rm -f "$files"/*.sig "$files"/latest.json

# Sign the update files (Tauri reads the key password from the environment).
shopt -s nullglob
updates=("$files"/Sharere-darwin-*.app.tar.gz "$files"/*_x64-setup.exe "$files"/*_amd64.AppImage)
[ "${#updates[@]}" -eq 4 ] || { echo "expected 4 update files, found ${#updates[@]}: has the build finished?"; exit 1; }
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD
TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$password"
unset password
for f in "${updates[@]}"; do
  (cd "$here/../apps/desktop/src-tauri" && cargo tauri signer sign --private-key-path "$KEY" "$f" >/dev/null)
  [ -s "$f.sig" ] || { echo "signing $f failed"; exit 1; }
done
unset TAURI_SIGNING_PRIVATE_KEY_PASSWORD

python3 "$here/latest_json.py" "$tag" "$files" "$here/../CHANGELOG.md" > "$files/latest.json"

gh release view "$tag" --repo "$SOURCE" --json body --jq .body > "$work/notes.md"
if gh release view "$tag" --repo "$PUBLIC" >/dev/null 2>&1; then
  gh release upload "$tag" "$files"/* --repo "$PUBLIC" --clobber
else
  gh release create "$tag" "$files"/* --repo "$PUBLIC" --title "Sharere $tag" \
    --notes-file "$work/notes.md" --latest
fi
echo "Published: https://github.com/$PUBLIC/releases/tag/$tag"
