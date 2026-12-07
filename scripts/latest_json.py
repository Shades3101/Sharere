"""Builds the updater manifest (latest.json) for a release.

Usage: latest_json.py <tag> <folder with the update files and their .sig files> <CHANGELOG.md>

Run by scripts/publish-release.sh after it signed the update files.

Installed apps download latest.json from the public releases repository
and, if its version is newer, the file for their platform. Each download is
checked against the signature listed here (made with Sharere's update key).
"""

import datetime
import json
import pathlib
import re
import sys

PUBLIC = "https://github.com/Shades3101/sharere-releases/releases/download"

# Updater platform -> pattern of its signature file in the release.
PLATFORMS = {
    "darwin-x86_64": r"^Sharere-darwin-x86_64\.app\.tar\.gz\.sig$",
    "darwin-aarch64": r"^Sharere-darwin-aarch64\.app\.tar\.gz\.sig$",
    "windows-x86_64": r"_x64-setup\.exe\.sig$",
    "linux-x86_64": r"_amd64\.AppImage\.sig$",
}


def notes_for(version: str, changelog: str) -> str:
    """This version's section of CHANGELOG.md."""
    m = re.search(rf"^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## \[|\Z)", changelog, re.S | re.M)
    if not m:
        return ""
    # Without the link definitions kept at the end of the file.
    lines = [line for line in m.group(1).splitlines() if not re.match(r"^\[[^\]]+\]: ", line)]
    return "\n".join(lines).strip()


def manifest(tag: str, sig_dir: pathlib.Path, changelog: str) -> dict:
    version = tag.removeprefix("v")
    platforms = {}
    for key, pattern in PLATFORMS.items():
        hits = sorted(p for p in sig_dir.iterdir() if re.search(pattern, p.name))
        if len(hits) != 1:
            sys.exit(f"{key}: expected one signature file, found {[h.name for h in hits]}")
        sig = hits[0]
        platforms[key] = {
            "signature": sig.read_text().strip(),
            "url": f"{PUBLIC}/{tag}/{sig.name.removesuffix('.sig')}",
        }
    return {
        "version": version,
        "notes": notes_for(version, changelog),
        "pub_date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": platforms,
    }


if __name__ == "__main__":
    tag, sig_dir, changelog = sys.argv[1], pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3])
    print(json.dumps(manifest(tag, sig_dir, changelog.read_text()), indent=2))
