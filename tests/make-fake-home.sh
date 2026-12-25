#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Builds a synthetic Linux user profile (XDG layout) for delete tests; the Linux twin of
# make-fake-home.ps1. Never point it at a real profile: the folder is wiped first.
# Usage: sh tests/make-fake-home.sh <scratch>/fakehome
set -eu
ROOT="${1:-}"
case "$ROOT" in
  *fakehome*) ;;
  *) echo "Root must be a scratch folder whose path contains fakehome" >&2; exit 1 ;;
esac
rm -rf "$ROOT"
mkdir -p "$ROOT"

# F <relative path> <KiB> [fill char]
F() {
  mkdir -p "$(dirname "$ROOT/$1")"
  head -c "$(($2 * 1024))" /dev/zero | tr '\0' "${3:-x}" > "$ROOT/$1"
}
# old <relative path> <days>: set the modification time N days back. Linux cannot set the birth
# time: a musl build of diskmop has no birth time and goes by mtime (these entries count as old),
# a glibc build reads the birth time and sees them as new.
old() {
  s=$(($(date +%s) - $2 * 86400))
  t=$(date -d "@$s" +%Y%m%d%H%M 2>/dev/null || date -r "$s" +%Y%m%d%H%M) # GNU, else BSD (macOS)
  find "$ROOT/$1" -exec touch -t "$t" {} +
}

# real projects (marker present) -> must be found
F 'Documents/Projects/webapp/package.json' 1
F 'Documents/Projects/webapp/node_modules/react/index.js' 300
F 'Documents/Projects/webapp/.next/cache/a.bin' 200
F 'Documents/Projects/rusty/Cargo.toml' 1
F 'Documents/Projects/rusty/target/release/app' 400
F 'Documents/Projects/dotnet/App.csproj' 1
F 'Documents/Projects/dotnet/bin/Debug/app.dll' 100
F 'Documents/Projects/dotnet/obj/project.assets.json' 50
F 'Documents/Projects/py/.venv/pyvenv.cfg' 1
F 'Documents/Projects/py/.venv/lib/python3.12/site-packages/x.py' 250
F 'Documents/Projects/py/src/__pycache__/m.cpython-312.pyc' 20
# read-only folder inside node_modules, like the Go module cache (must still be deletable)
F 'Documents/Projects/webapp/node_modules/ro/locked.txt' 10
chmod 555 "$ROOT/Documents/Projects/webapp/node_modules/ro"
# LOOKALIKES (no marker) -> must NOT be found
F 'Documents/Notes/node_modules/mine.txt' 100
F 'Documents/Notes/target/report.docx' 100
F 'Documents/Notes/bin/tool' 100
F 'Documents/Notes/dist/site.html' 100
# skeleton of an offloaded folder -> skipped
F 'Documents/Projects/offloaded/_DATA-ON-SSD.offloaded-to-ssd.txt' 1
F 'Documents/Projects/offloaded/package.json' 1
F 'Documents/Projects/offloaded/node_modules/x.js' 100
# symlink pointing at a precious folder -> never followed/deleted through
F 'Precious/keep-me.txt' 500
ln -s "$ROOT/Precious" "$ROOT/Documents/Projects/webapp/node_modules/linked"
# tool & AI caches
F '.npm/_cacache/a' 300
F '.cache/pip/b' 200
F '.config/Claude/Cache/Cache_Data/f_0001' 150
F '.config/Claude/Local Storage/leveldb/keep.ldb' 50
F '.config/Code/CachedData/x/y' 120
F '.claude/debug/log1.txt' 40
F '.claude/projects/p/chat.jsonl' 80
# temp: one old, one fresh
F 'tmp/old-dir/a.tmp' 60
F 'tmp/fresh.tmp' 60
# duplicates (>= 1 MB): 3 identical, 1 same size different tail, 1 hardlink of first
F 'Downloads/movie.mp4' 2048 a
F 'Documents/copy/movie (1).mp4' 2048 a
F 'Desktop/movie-backup.mp4' 2048 a
F 'Downloads/other.mp4' 2047 a
head -c 1023 /dev/zero | tr '\0' a >> "$ROOT/Downloads/other.mp4"
printf 'B' >> "$ROOT/Downloads/other.mp4"
old 'Documents/copy/movie (1).mp4' 100
ln "$ROOT/Downloads/movie.mp4" "$ROOT/Downloads/movie-hardlink.mp4"

# login / session data that must survive cache cleaning (default: keep logins)
F '.cache/google-chrome/Default/Cache/Cache_Data/data_1' 200
F '.cache/google-chrome/Default/Cache/Cache_Data/Cookies' 5
F '.config/google-chrome/Default/Network/Cookies' 30
F '.config/google-chrome/Default/Login Data' 20
F '.config/google-chrome/Default/History' 40
F '.cache/huggingface/token' 1
F '.cache/huggingface/hub/models--x/blob' 300
# AI model stores: one item per HF repo and per LM Studio model (new and old layout)
F '.cache/huggingface/hub/models--org--tiny-llm/blobs/b1' 120
F '.cache/huggingface/hub/datasets--org--tiny-set/blobs/b2' 40
F '.lmstudio/models/pub/tiny-gguf/tiny.Q4.gguf' 400
F '.cache/lm-studio/models/pub2/old-model/old.gguf' 80
F '.npm/_logs/debug.log' 5
F '.npm/auth-token.json' 1
F 'tmp/old-dir/gh-session.json' 1
F '.config/Claude/Cache/Cache_Data/Cookies' 5
# dev folder: an 'auth' package inside the deps folder must still be deleted
F 'Documents/Projects/webapp/node_modules/next-auth/index.js' 50
# personal: one old and one recent Claude Code conversation
F '.claude/projects/p/old-chat.jsonl' 70
F '.claude/projects/p/new-chat.jsonl' 30
old '.claude/projects/p/old-chat.jsonl' 60
old 'tmp/old-dir' 20

echo 'tree ready'
