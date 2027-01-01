<div align="center">

<img src="assets/hurricane-banner.svg" alt="Hurricane v3.4.6 — Unified DX12 Host &amp; Frosted Glass UI" width="100%" />

<br />

[![Latest Release](https://img.shields.io/github/v/release/Kham-Dev/Hurricane?style=for-the-badge&color=BF3A54&label=Latest)](https://github.com/Kham-Dev/Hurricane/releases/latest)
![DirectX 12](https://img.shields.io/badge/DirectX-12-4ED1CD?style=for-the-badge&logoColor=081214)
![Single Binary](https://img.shields.io/badge/Build-Unified_AMD_%2B_NVIDIA-F4BC6C?style=for-the-badge)
![Zero Disk Copy](https://img.shields.io/badge/SoftStorage-0_GB_Copy-10161B?style=for-the-badge)
![Zero Donations](https://img.shields.io/badge/Community-Zero_Donations-6AD49B?style=for-the-badge)

</div>

---

## Overview

**Hurricane** is a unified single-binary Windows DirectX 12 host, native desktop launcher, live in-game settings overlay, and mod manager. One `Hurricane.exe` adapts automatically at runtime to both **AMD Radeon** and **NVIDIA GeForce RTX** hardware with zero-disk streaming, pre-compiled DX12 pipeline caching, and live graphics/camera/post-FX controls.

---

## What’s New & Inside v3.4.6

| | Feature | Details |
| :---: | :--- | :--- |
| **Interface** | **Frosted Glass UI + Bundled Inter Font** | Linear-space 4-pass Dual-Kawase frosted glass blur (`SDR` gamma 2.2 + `HDR10` ST.2084 PQ), SDF rounded corners, bundled SIL OFL 1.1 **Inter** typography with tabular digits across the Launcher, F10 menu, and F9 performance HUD, plus CPU/GPU/VRAM impact tags. |
| **Unified** | **Single `Hurricane.exe` Binary** | Automatically adapts at runtime to AMD (AGS 6.3.1 / FidelityFX 2.4.0 / plain DX12) and NVIDIA (Streamline / NGX) GPUs—no separate vendor builds or helper executables. |
| **Streaming** | **Zero-Disk SoftStorage & Pre-Launch Pipelines** | Streams textures directly from your existing install with overlapped decoding and retained VRAM caching (0 GB offline disk copy), paired with the universal 53,236-pipeline `pipelines.list` for upfront pre-launch DX12 compilation. |
| **Live Controls** | **Live FOV, Post-FX & Gamepad Shortcut** | Adjust **Gameplay FOV** (`80 %`–`150 %`), **Colour grading**, **Vignette**, **Heat haze**, RenoDX HDR grading, and densities live in-game without restarting. Open F10 from any controller with **`RB + D-Pad Up`** (`R1 + D-Pad Up`). |
| **Stability** | **Crash Guards & Trial Rollback** | Built-in physics contact & runtime exception guards, full DLSS-G focus/Alt-Tab recovery watchdog, RT local shadow safety gate, and automatic `tried_settings.ini` rollback if an upscaler/FG change crashes before 30 clean presents. |
| **Mods** | **Verified Mod Ecosystem & VISE Auto-Routing** | One-click SHA-256-verified installers for **VISE**, **ViceHook**, and **ScriptHookVI** with automatic `vise_plugin_init` export detection, companion folder extraction, conflict guards, and live On/Off toggling for `.asi`, `.dll`, Lua/Luau, and folder mods. |
| **Input** | **TrueKeys & Universal Controllers** | Native keyboard & mouse (`TrueKeys`) alongside Xbox/XInput, PlayStation DualSense (adaptive triggers, haptics, lightbar, touchpad, speaker), DualShock 4, and USB/Bluetooth HID controllers. |
| **Engine** | **CPU & Shader Engineering** | 8-worker subrender with 3 lent beside contexts, 104 fast-simulation patches + 16 verified parked hooks, X3D CCD pinning, lighting/shadow/reflection shader repairs, and an elevated helper for NVIDIA’s 2048 MiB driver shader heap. |

---

## GPU Feature Matrix

| Capability | NVIDIA GeForce RTX | AMD Radeon |
| :--- | :--- | :--- |
| **DX12 Backend** | Unified DX12 + 2048 MiB DRS Shader Heap | AGS 6.3.1 Hardware Intrinsics (Plain DX12 fallback on Wine/Proton) |
| **Upscaling** | DLSS (CNN / Transformer), Ray Reconstruction (D/E/F), Max Ray Tracing, Native, Built-in | FSR 4 (Auto / INT8 / INT8 Lite), Native, Built-in |
| **Frame Generation** | Built-in Streamline DLSS-G 2x–6x (works on Native & DLSS) + Ada MFG + Alt-Tab recovery | Driver-level AFMF 2 via Adrenalin |
| **Low Latency** | NVIDIA Reflex (with CPU-bound auto-bypass) | AMD Anti-Lag 2 (native driver extension) |
| **Neural Rendering** | Bring-your-own signed `nvngx_dlssnr.dll` support (`Ctrl+F3` live toggle) | — |
| **Runtimes Setup** | One-click SHA-256 download in launcher **Runtimes** tab | AGS 6.3.1 & FidelityFX 2.4.0 bundled out of the box |

---

## Quick Start

1. Download **`Hurricane-v3.4.6-portable-x86_64-v3.zip`** from [Releases](https://github.com/Kham-Dev/Hurricane/releases/latest).
2. Extract into its own clean folder (never inside the game folder).
3. Run **`Hurricane.exe`** and pick your verified game folder.
4. *(NVIDIA users)* Open the **Runtimes** tab for one-click verified DLSS / Ray Reconstruction / Streamline setup.
5. In-game: press **`F10`** (or **`RB + D-Pad Up`** / **`R1 + D-Pad Up`** on gamepad) for the frosted-glass settings menu, and **`F9`** to cycle the performance HUD.

### Upgrading from Earlier Versions

- **From `v3.4.0`–`v3.4.5`:** Extract in place over your existing Hurricane folder—all saves, settings, translated shaders, and compiled DX12 pipelines are preserved automatically.
- **From legacy `v2.x`:** Saves (`data\saves\`), your game folder path, and your `mods\` folder are preserved automatically while incompatible legacy config files and obsolete folders are cleaned up on first start.

---

## Zero Donations & License

Hurricane is a 100% free, non-commercial community project—no paywalls, no Patreon, no donations.  
See [LICENSE](LICENSE).
