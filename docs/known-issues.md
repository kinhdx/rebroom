# Known issues

## Windows warns about an unknown publisher

The beta is not code-signed, so SmartScreen can show "Windows protected your PC". Check the file
first, then choose **More info > Run anyway**:

```
Get-FileHash .\rebroom-<version>-windows-x64.zip
```

The hash must equal the one in `SHA256SUMS` on the release page. If they differ, do not run it.

## An antivirus flags rebroom or its scheduled task

`rebroom schedule on` creates a task that starts `conhost --headless rebroom notify`, and the
notification is shown by `powershell -EncodedCommand`. Malware uses the same building blocks, so a
scanner may object. The task only exists after you turn it on; it scans, shows a notification and
deletes nothing. `rebroom schedule off` removes it.

A false alarm can be reported to Microsoft at https://www.microsoft.com/wdsi/filesubmission.

## Before you uninstall or move rebroom

Run `rebroom schedule off` first. The task stores the full path of the program and fails every time
once the program is gone. Then delete the program and, if you like, its data folder
(see `PRIVACY.md`).

## Cleaning

- Deleted caches and build folders cannot be brought back; `rebroom undo` only restores what went to
  the Recycle Bin or Trash, and only from the last cleanup.
- Files a running program holds open stay behind. The result names the program (Windows only, and
  not for items moved to the Recycle Bin). Close it and clean again.
- Duplicates: files that OneDrive or another sync program keeps online only are skipped, so the
  search downloads nothing. Synced files that are on the disk are compared like any other; moving
  one to the Recycle Bin also removes it at the sync service, as deleting it in Explorer would.
- Sizes can be up to 24 hours old when a program appends to a file in place. `--no-cache` measures
  everything again. The same goes for space shared through hard links after another folder that
  shares it was deleted.
- "Whole disk" cannot look into folders that need administrator rights (Microsoft Store apps,
  System Volume Information). They are part of the row "Not readable", together with the space
  Windows reserves for updates.

## Platforms

- **Linux:** entries in `/tmp` are only shown. Duplicates on another volume than your home folder are
  not moved to the Trash. There is no scheduled check yet.
- **macOS:** view only, and no binary is released yet.
- **Windows on ARM:** only the x64 build exists; it has not been tried on ARM.
