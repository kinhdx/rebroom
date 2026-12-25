# SPDX-License-Identifier: GPL-3.0-or-later
# Runs a built rebroom on a synthetic profile and checks on disk what went and what stayed,
# without trusting the numbers rebroom prints. Works in Windows PowerShell 5.1 and in pwsh.
#   tests/smoke.ps1 -Exe <rebroom> -Root <scratch>/fakehome [-Lang en|vi]
# -Root is wiped first. On macOS rebroom is view only, so there everything must stay.
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Root, [string]$Lang = 'en')
$ErrorActionPreference = 'Stop'
if ($Root -notmatch 'fakehome') { throw 'Root must be a scratch folder whose path contains fakehome' }
$onMac = [bool](Get-Variable IsMacOS -ValueOnly -ErrorAction SilentlyContinue)
$onLinux = [bool](Get-Variable IsLinux -ValueOnly -ErrorAction SilentlyContinue)

if ($onMac -or $onLinux) {
    sh "$PSScriptRoot/make-fake-home.sh" $Root
    if ($LASTEXITCODE) { throw 'make-fake-home.sh failed' }
} else {
    & "$PSScriptRoot/make-fake-home.ps1" -Root $Root
}

function Invoke-Rebroom([string[]]$Arguments) {
    & $Exe @Arguments --home $Root --lang $Lang | Out-Host
    if ($LASTEXITCODE) { throw "rebroom $Arguments exited $LASTEXITCODE" }
}
$projects = 'Documents/Projects'
$modules = 'node_' + 'modules'
$gone = @("$projects/webapp/$modules", "$projects/webapp/.next", "$projects/rusty/target",
    "$projects/dotnet/bin", "$projects/dotnet/obj", "$projects/py/.venv", "$projects/py/src/__pycache__")
$kept = @("Documents/Notes/$modules/mine.txt", 'Documents/Notes/target/report.docx', 'Documents/Notes/dist/site.html',
    "$projects/webapp/package.json", "$projects/offloaded/$modules/x.js", 'Precious/keep-me.txt',
    '.cache/huggingface/token', '.claude/projects/p/chat.jsonl', '.claude/projects/p/old-chat.jsonl',
    '.claude/projects/p/new-chat.jsonl', 'Downloads/other.mp4')
if ($onMac -or $onLinux) {
    $gone += '.npm/_cacache', '.config/Code/CachedData/x', '.config/Claude/Cache/Cache_Data/f_0001'
    $kept += '.config/google-chrome/Default/Network/Cookies', '.config/google-chrome/Default/Login Data',
        '.config/google-chrome/Default/History', '.config/Claude/Local Storage/leveldb/keep.ldb',
        '.config/Claude/Cache/Cache_Data/Cookies', 'tmp/fresh.tmp', 'tmp/old-dir/a.tmp'
} else {
    $chrome = 'AppData/Local/Google/Chrome/User Data/Default'
    $gone += 'AppData/Local/npm-cache/_cacache', 'AppData/Local/pip/cache/b', 'AppData/Local/Temp/old-dir/a.tmp',
        'AppData/Roaming/Claude/Cache/Cache_Data/f_0001'
    $kept += "$chrome/Network/Cookies", "$chrome/Login Data", "$chrome/History", 'AppData/Local/Temp/fresh.tmp',
        'AppData/Local/Temp/old-dir/gh-session.json', 'AppData/Roaming/Claude/Local Storage/leveldb/keep.ldb',
        'AppData/Roaming/Claude/Cache/Cache_Data/Cookies'
}
$bad = @()
function Test-Tree([string]$Step, [string[]]$MustStay, [string[]]$MustGo) {
    foreach ($p in $MustStay) { if (-not (Test-Path -LiteralPath (Join-Path $Root $p))) { $script:bad += "${Step}: lost $p" } }
    foreach ($p in $MustGo) { if (Test-Path -LiteralPath (Join-Path $Root $p)) { $script:bad += "${Step}: still there $p" } }
}

# the fixture itself must hold every path, or a check on it would prove nothing
Test-Tree 'fixture' ($kept + $gone) @()
Invoke-Rebroom scan
Invoke-Rebroom --render-test
Test-Tree 'read-only commands' ($kept + $gone) @()
Invoke-Rebroom scan, --auto-delete
if ($onMac) { Test-Tree 'view only' ($kept + $gone) @() } else { Test-Tree 'clean' $kept $gone }
# of the identical files at least one copy stays
$copies = 'Downloads/movie.mp4', 'Downloads/movie-hardlink.mp4', 'Documents/copy/movie (1).mp4', 'Desktop/movie-backup.mp4'
if (-not ($copies | Where-Object { Test-Path -LiteralPath (Join-Path $Root $_) })) { $bad += 'every duplicate copy is gone' }

if ($bad) { $bad | Out-Host; throw "$($bad.Count) checks failed ($Lang)" }
"smoke test passed ($Lang): $($kept.Count) kept, $($gone.Count) $(if ($onMac) { 'untouched' } else { 'removed' })"
