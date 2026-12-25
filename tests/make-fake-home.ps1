# SPDX-License-Identifier: GPL-3.0-or-later
param([string]$Root)
# Builds a synthetic user profile for delete tests. Never point -Root at a real profile: the folder is wiped first.
if (-not $Root -or -not ($Root -match "fakehome")) { throw "Root must be a scratch folder whose path contains fakehome" }
$ErrorActionPreference = 'Stop'
if (Test-Path $Root) { cmd /c rmdir /s /q "$Root" }
function F($p, [int]$kb, [string]$fill = 'x') {
    $full = Join-Path $Root $p
    New-Item -ItemType Directory -Force (Split-Path $full) | Out-Null
    [IO.File]::WriteAllBytes($full, [byte[]](,[byte][char]$fill[0] * ($kb * 1024)))
}
# real projects (marker present) -> must be found
F 'Documents\Projects\webapp\package.json' 1
F 'Documents\Projects\webapp\node_modules\react\index.js' 300
F 'Documents\Projects\webapp\.next\cache\a.bin' 200
F 'Documents\Projects\rusty\Cargo.toml' 1
F 'Documents\Projects\rusty\target\release\app.exe' 400
F 'Documents\Projects\dotnet\App.csproj' 1
F 'Documents\Projects\dotnet\bin\Debug\app.dll' 100
F 'Documents\Projects\dotnet\obj\project.assets.json' 50
F 'Documents\Projects\py\.venv\pyvenv.cfg' 1
F 'Documents\Projects\py\.venv\Lib\site-packages\x.py' 250
F 'Documents\Projects\py\src\__pycache__\m.cpython-312.pyc' 20
# read-only file inside node_modules (must still be deletable)
F 'Documents\Projects\webapp\node_modules\ro\locked.txt' 10
Set-ItemProperty (Join-Path $Root 'Documents\Projects\webapp\node_modules\ro\locked.txt') -Name IsReadOnly -Value $true
# LOOKALIKES (no marker) -> must NOT be found
F 'Documents\Notes\node_modules\mine.txt' 100
F 'Documents\Notes\target\report.docx' 100
F 'Documents\Notes\bin\tool.exe' 100
F 'Documents\Notes\dist\site.html' 100
# skeleton of an offloaded folder -> skipped
F 'Documents\Projects\offloaded\_DATA-ON-SSD.offloaded-to-ssd.txt' 1
F 'Documents\Projects\offloaded\package.json' 1
F 'Documents\Projects\offloaded\node_modules\x.js' 100
# junction pointing at a precious folder -> never followed/deleted through
F 'Precious\keep-me.txt' 500
New-Item -ItemType Junction -Path (Join-Path $Root 'Documents\Projects\webapp\node_modules\linked') -Target (Join-Path $Root 'Precious') | Out-Null
# tool & AI caches
F 'AppData\Local\npm-cache\_cacache\a' 300
F 'AppData\Local\pip\cache\b' 200
F 'AppData\Roaming\Claude\Cache\Cache_Data\f_0001' 150
F 'AppData\Roaming\Claude\Local Storage\leveldb\keep.ldb' 50
F 'AppData\Roaming\Code\CachedData\x\y' 120
F '.claude\debug\log1.txt' 40
F '.claude\projects\p\chat.jsonl' 80
# temp: one old, one fresh
F 'AppData\Local\Temp\old-dir\a.tmp' 60
F 'AppData\Local\Temp\fresh.tmp' 60
# VS Code's downloaded update: its own item, deletable whatever its age
F 'AppData\Local\Temp\vscode-stable-user-x64\CodeUserSetup-stable-abc.exe' 500
$old = (Get-Date).AddDays(-20)
Get-ChildItem (Join-Path $Root 'AppData\Local\Temp\old-dir') -Recurse | ForEach-Object { $_.LastWriteTime = $old; $_.CreationTime = $old }
$od = Get-Item (Join-Path $Root "AppData\Local\Temp\old-dir"); $od.LastWriteTime = $old; $od.CreationTime = $old
# duplicates (>= 1 MB): 3 identical, 1 same size different tail, 1 hardlink of first
F 'Downloads\movie.mp4' 2048 'a'
F 'Documents\copy\movie (1).mp4' 2048 'a'
F 'Desktop\movie-backup.mp4' 2048 'a'
F 'Downloads\other.mp4' 2048 'a'
$fs = [IO.File]::OpenWrite((Join-Path $Root 'Downloads\other.mp4')); $fs.Seek(-1, 'End') | Out-Null; $fs.WriteByte(66); $fs.Close()
(Get-Item (Join-Path $Root 'Documents\copy\movie (1).mp4')).LastWriteTime = (Get-Date).AddDays(-100)
New-Item -ItemType HardLink -Path (Join-Path $Root 'Downloads\movie-hardlink.mp4') -Target (Join-Path $Root 'Downloads\movie.mp4') | Out-Null

# login / session data that must survive cache cleaning (default: keep logins)
F 'AppData\Local\Google\Chrome\User Data\Default\Cache\Cache_Data\data_1' 200
F 'AppData\Local\Google\Chrome\User Data\Default\Network\Cookies' 30
F 'AppData\Local\Google\Chrome\User Data\Default\Login Data' 20
F 'AppData\Local\Google\Chrome\User Data\Default\History' 40
F 'AppData\Local\Google\Chrome\User Data\Default\Local Storage\leveldb\000003.log' 10
F '.cache\huggingface\token' 1
F '.cache\huggingface\hub\models--x\blob' 300
# AI model stores: one item per HF repo and per LM Studio model (new and old layout)
F '.cache\huggingface\hub\models--org--tiny-llm\blobs\b1' 120
F '.cache\huggingface\hub\datasets--org--tiny-set\blobs\b2' 40
F '.lmstudio\models\pub\tiny-gguf\tiny.Q4.gguf' 400
F '.cache\lm-studio\models\pub2\old-model\old.gguf' 80
F 'AppData\Local\npm-cache\_logs\debug.log' 5
F 'AppData\Local\npm-cache\auth-token.json' 1
F 'AppData\Local\Temp\old-dir\gh-session.json' 1
F 'AppData\Roaming\Claude\Cache\Cache_Data\Cookies' 5
# dev folder: an 'auth' package inside the deps folder must still be deleted
F 'Documents\Projects\webapp\node_modules\next-auth\index.js' 50
# personal: one old and one recent Claude Code conversation
F '.claude\projects\p\old-chat.jsonl' 70
F '.claude\projects\p\new-chat.jsonl' 30
$o2 = Get-Item (Join-Path $Root '.claude\projects\p\old-chat.jsonl'); $o2.LastWriteTime = (Get-Date).AddDays(-60); $o2.CreationTime = (Get-Date).AddDays(-60)
$old = (Get-Date).AddDays(-20)
Get-ChildItem (Join-Path $Root 'AppData\Local\Temp\old-dir') -Recurse | ForEach-Object { $_.LastWriteTime = $old; $_.CreationTime = $old }
$od = Get-Item (Join-Path $Root "AppData\Local\Temp\old-dir"); $od.LastWriteTime = $old; $od.CreationTime = $old

'tree ready'
