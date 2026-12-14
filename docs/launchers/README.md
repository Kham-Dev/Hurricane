# Windows Launcher (`Hurricane.exe`)

Hurricane ships a native Win32/Rust launcher (`Hurricane.exe`) in the root of your `Larp\` folder (next to `bin\`, `controls.ini`, `cache\`, and `data\`).

The legacy upstream `.bat` templates are superseded by `Hurricane.exe`, which natively handles:

- **Automatic game folder detection** (writes `game-dir.txt` as UTF-8 without BOM).
- **One-click NVIDIA shader-heap setup** (`bin\larp-hurricane.exe nv-profile`).
- **Seamless KB+M, Xbox, and PlayStation (DualSense / DualShock 4) support** without separate batch scripts or PowerShell wrappers.
- **Built-in save backup/restore and GitHub Releases updater** using pure-Rust ZIP handling (no external shell scripts).
