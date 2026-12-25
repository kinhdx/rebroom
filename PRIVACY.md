# Privacy

diskmop has no telemetry, no account, no update check and no crash reporting. It contains no
networking code and no HTTP library, so nothing about your computer is sent to its authors.

## When something can reach the network

| When | What happens |
|---|---|
| Scanning, cleaning, undoing, the scheduled check | diskmop itself makes no connection. |
| Docker is installed | diskmop runs `docker`, which talks to the Docker engine you configured. That is normally on this computer; if `DOCKER_HOST` or a Docker context names a remote engine, it is that one. |
| Ollama is installed | diskmop runs `ollama list` (and `ollama rm` for a model you clean). It talks to the Ollama server on this computer, or to the one in `OLLAMA_HOST`. |
| You clean files in a synced folder (OneDrive, Dropbox...) | The sync program passes the removal on to its cloud, as with any deletion. |
| After cleaning a cache | The tool that owns it (npm, pip, a browser...) downloads what it needs the next time you use it. |

## What it reads

File names, sizes and dates in your user profile and in the known cache locations; the contents of
possible duplicates, to compare them; the list of running programs with their folders, memory use
and, on Windows, listening ports. All of this stays in memory, apart from the files below.

## What it writes

Everything goes to one folder: `%LOCALAPPDATA%\diskmop` on Windows, `diskmop` in your local data
folder (`~/.local/share`) on Linux.

| File | Content |
|---|---|
| `diskmop-YYYY-MM-DD.log` | What was cleaned, with full paths, and what failed. |
| `undo.tsv` | The paths of past cleanups, for `diskmop undo`. |
| `scan-cache.tsv` | Folder paths and sizes, to make the next scan faster. |
| `notify-last.txt` | Time and result of the last scheduled check. |

These files contain your folder names, so look through a log before you share it. You can delete the
folder at any time; you only lose the history and `diskmop undo`. Turning on the schedule or
compacting a virtual disk also writes a small file to the temp folder for a moment. `--card` prints a
summary without any paths, meant for sharing.
