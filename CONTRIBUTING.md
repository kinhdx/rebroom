# Contributing

Thank you for trying diskmop.

## What helps most

- **Bug reports.** Say what you ran, what you expected and what happened. Add the lines of the day
  from the log (`%LOCALAPPDATA%\diskmop\diskmop-YYYY-MM-DD.log` on Windows) after removing anything
  private: the log contains paths.
- **A cache or tool diskmop does not know yet.** Name the tool, where it keeps the data on each
  system, and how the data comes back after it is deleted (downloaded again, rebuilt, lost).
- **A false alarm from an antivirus**, with the name of the product and of the detection.

## Code changes

Pull requests with code are not accepted for now. The project owner keeps the copyright of the whole
code base so that it can also be offered under other terms than the GPL, and that only works while
every line has one owner. Please open an issue instead and describe the change; fixes are then
written in the project.

Corrections to the documentation and to the translations in `diskmop-core/locales/` are welcome as
issues too.

## Safety rules that will not change

- Scanning never changes anything.
- Nothing is removed without a tick and a confirmation.
- Logins and sessions are kept by default; personal data is view only by default.
- Duplicates go to the Recycle Bin or Trash, and one copy of each group is always kept.
