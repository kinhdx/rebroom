# Packaging

The manifests point at a published release and carry the SHA-256 of its Windows zip from
`SHA256SUMS`. For a new release, change the version, the URL and the hash.

- **Scoop:** `scoop/rebroom.json` goes in a bucket repository; users then run
  `scoop bucket add rebroom https://github.com/kinhdx/scoop-rebroom` and `scoop install rebroom`.
  Installing, updating and uninstalling this way has been tried on Windows 11.
- **winget:** the three files in `winget/` pass `winget validate`. Before sending them to
  `microsoft/winget-pkgs`, try `winget install --manifest packaging/winget` on a clean machine.
  `0.1.0-beta.4` has been sent and is waiting for review; send newer versions after it is merged.
