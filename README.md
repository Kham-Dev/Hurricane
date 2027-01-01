<div align="center">

<img src="assets/hurricane-banner.svg" alt="Hurricane — EngineHook v3.4" width="100%" />

<br />

[![Latest Release](https://img.shields.io/github/v/release/Kham-Dev/Hurricane?style=for-the-badge&color=FF5C97&label=Latest)](https://github.com/Kham-Dev/Hurricane/releases/latest)
![DirectX 12](https://img.shields.io/badge/DirectX-12-44E0A8?style=for-the-badge)
![Single Binary](https://img.shields.io/badge/Build-Unified_AMD_%2B_NVIDIA-B77CFF?style=for-the-badge)
![Zero Disk Copy](https://img.shields.io/badge/SoftStorage-0_GB_Copy-291634?style=for-the-badge)
![Zero Donations](https://img.shields.io/badge/Community-Zero_Donations-3FB950?style=for-the-badge)

</div>

---

## What’s Inside v3.4

| | Feature | Details |
| :---: | :--- | :--- |
| **Unified** | **Single `Hurricane.exe` Binary** | Automatically adapts at runtime to AMD (AGS 6.3.1 / plain DX12) and NVIDIA (Streamline) GPUs—no separate vendor builds, no extra helper executables. |
| **Streaming** | **Zero-Disk SoftStorage** | Streams textures directly from your existing install with overlapped decoding and retained VRAM caching—no 190 GB offline disk copy required. |
| **Interface** | **Nocturne Bento Studio + F10 / F9** | Vice-Rose themed native Win32 launcher with pixel-buffer ambient glows & vector glyphs, redesigned live F10 settings overlay, and Top-Right F9 performance HUD. |
| **Mods** | **One-Click Verified Mod Ecosystem** | Built-in SHA-256-verified installers for VISE, ViceHook, and ScriptHookVI with in-memory extraction, automatic conflict guards, auto-parked F4 trainers, and live On/Off toggling for ASI, DLL, Lua/Luau, and folder mods. |
| **Input** | **TrueKeys & Universal Controllers** | Native keyboard & mouse (`TrueKeys`) alongside XInput, Microsoft GameInput XInput shim, PlayStation DualSense (adaptive triggers, haptics, lightbar, touchpad), Stadia, and third-party USB/Bluetooth HID pads (GameSir, 8BitDo, Flydigi, Switch, DirectInput). |
| **Engine** | **CPU & Shader Engineering** | 8-worker subrender with 3 lent beside contexts, 104 fast-simulation patches + 16 verified parked hooks, X3D CCD pinning, lighting & shadow shader repairs, and an elevated helper for NVIDIA’s 2048 MiB driver shader heap. |

---

## GPU Feature Matrix

| Capability | NVIDIA GeForce RTX | AMD Radeon |
| :--- | :--- | :--- |
| **DX12 Backend** | Unified DX12 + 2048 MiB DRS Shader Heap | AGS 6.3.1 Hardware Intrinsics (Plain DX12 fallback on Wine/Proton) |
| **Upscaling** | DLSS (CNN / Transformer), Ray Reconstruction, Native, Built-in | FSR 4 (Auto / INT8 / INT8 Lite), Native, Built-in |
| **Frame Generation** | Built-in Streamline DLSS-G 2x–6x (works on Native & DLSS) + Ada MFG | Driver-level AFMF 2 via Adrenalin (no built-in AMD FG yet) |
| **Low Latency** | NVIDIA Reflex (with CPU-bound auto-bypass) | AMD Anti-Lag 2 (native driver extension) |
| **Runtimes Setup** | One-click SHA-256 download in launcher **Runtimes** tab | AGS 6.3.1 & FidelityFX 2.4.0 bundled out of the box |

---

## Quick Start

1. Download **`Hurricane-v3.4.0-portable-x86_64-v3.zip`** from [Releases](https://github.com/Kham-Dev/Hurricane/releases/latest).
2. Extract into its own clean folder (never inside the game folder).
3. Run **`Hurricane.exe`** and pick your verified game folder.
4. *(NVIDIA users)* Open the **Runtimes** tab for one-click verified DLSS / Ray Reconstruction / Streamline setup.

### Upgrading from Hurricane v2.x

- Both the v2.x in-launcher auto-updater and manual extraction upgrade cleanly in-place on Intel and AMD CPUs.
- **Preserved:** All game saves (migrated automatically to `data\saves\`), your configured game folder path, and your `mods\` folder.
- **Reset:** Incompatible legacy v2.x settings (`hurricane.ini`, `options.ini`, legacy `settings.ini`) are cleanly dropped so v3.4 starts on fresh defaults.
- **Cleaned:** Obsolete legacy `bin\`, `cache\`, `locales\`, and batch scripts are removed automatically on first start.

---

## Zero Donations & License

Hurricane is a 100% free, non-commercial community project—no paywalls, no Patreon, no donations.  
See [LICENSE](LICENSE).
