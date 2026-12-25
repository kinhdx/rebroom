# Packaging templates

Not published yet. After a release exists:

1. Put in the SHA-256 of the Windows zip from
   `SHA256SUMS`.
2. **Scoop:** put `scoop/diskmop.json` in a bucket repository; users then run
   `scoop bucket add diskmop https://github.com/kinhdx/scoop-diskmop` and `scoop install diskmop`.
3. **winget:** run `winget validate packaging/winget`, try `winget install --manifest packaging/winget`
   on a clean machine, then send the three files to `microsoft/winget-pkgs`.

The winget files pass `winget validate` once a real hash is filled in. The Scoop file has only been
checked to be valid JSON; it has not been installed from.
