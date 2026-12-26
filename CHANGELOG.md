# Changelog

## Hurricane v2.3.0
- **Native DX12 Stability & Visual Fixes**: Added shader-compile watchdog keepalive, early frame-pool & skeleton/record/unheld-resource crash guards, near/far clipping plane, glass, and water draw-order fixes, 4K/ultrawide >65,535-group indirect dispatch splitting, and lifted the 4K resolution cap on Full-detail reflections.
- **Patched Shader Pack (`HURRICN2`)**: Rebuilt all 12 far-lamp cube-array pixel shaders, added bindless heap-bounds checks and RX 9000 buffer-size handle isolation across 20,896 shaders, and patched 1,520 draw-stage shaders for Wave64 dual-word ballots (all validated via Windows SDK `dxil.dll`).
- **AMD / RX 9000 Support**: Added AMD `DxcCache` `.parc` tracking, eager compute PSO precompilation, driver-crash shader isolation, automatic single cache-refresh relaunch, worker thread priorities, and RX 9000 exact math for temporal resolves, GI probes, reflections, and local shadow denoisers.
- **Tree LOD Distance Slider**: Added a `1x`–`10x` (default `1x`) 3D tree distance multiplier in **Launcher → Settings → Graphics** and **F10 → Detail**.
- **Classic Engine Upgrades**: High-priority VRAM residency on title heaps, NVIDIA shared-shader PSO first-bind locking, hybrid-CPU DirectStorage P-core scheduling fix, and SDL body/trigger rumble stop retry.

## Hurricane v2.0.0
- **Native DX12 Core**: Direct PC Direct3D 12 shader renderer bundled alongside Classic Core (auto-enabled on supported NVIDIA GPUs; available as an opt-in Experimental mode on AMD and Intel GPUs with one-click fallback to Classic Core anytime).
- **Full Vendor Upscaling & Frame Generation in Native DX12**: Added NVIDIA DLSS Super Resolution (with Preset E CNN + Transformer presets) and DLSS Frame Generation (`2x–6x` with built-in Ada MFG), AMD FSR 3.1 / FSR 4 Super Resolution and Frame Generation (`2x`, HUD-clean scene interpolation), and Intel XeSS Super Resolution.
- **Visual & Shadow Accuracy**: Fixed blocky 16×16 sun-shadow tile artifacts with native unpromoted tile classification/packing shaders and wired live HDR Paper White brightness controls.
- **Streaming & Frame Generation Stability**: Restored triple-buffered swap-chain presentation (`3` back buffers) for smooth OBS/Discord streaming and added an automatic focused-only DLSS-G stuck-1.0× recovery watchdog.
- **Mod Runtime Compatibility**: Eliminated the VISE `VirtualQuery` scan storm so mods attach cleanly on the first tick, with zero extra setup required.
- **Streaming ZIP Updater**: Upgraded the in-app updater to stream large archives in low memory, cleanly terminate Native DX12 processes before updating, and deliver the full Native DX12 shader pack automatically on in-place upgrades.

## Hurricane v1.1.0
- Upgraded core Direct3D 12 runtime, thread placement, frame pacing, and full 196-file DXC shader replacement suite (Fat-LTO `x86-64-v3`).
- Rebuilt edge-to-edge full-screen Hurricane F10 settings menu across 16:9, 21:9, and 16:10 displays.
- Moved F9 overlay default to Top-Right with compact real FPS + FG pill + GPU % readout; kept bottleneck advice in F10 only.
- Added seamless `FSR → MVFG` automatic handoff for `3x–6x` frame generation and fixed MVFG `4x–6x` cadence frame drops.
- Synced `Unlimited` FPS across Launcher and F10 (240 Hz safe engine clock + unpaced frame waits) and unlocked Resolution editing in F10.
- Removed Neural Rendering / DLSS 5 menu entries and disabled it at runtime.
- Restored Hurricane window/taskbar icon (`WNDCLASSEXW` + `WM_SETICON`).

## Hurricane v1.0.2
- Disabled prebuilt BLAS compaction across GPUs to eliminate `DXGI_ERROR_DEVICE_HUNG` (`0x887A0006`) crashes.
- Added AMD FSR FG depth-compensated shadow fix and full-rate 1x sync default.

## Hurricane v1.0.0
- Built-in MVFG (`2x–6x`), Strix Halo UMA support, MSAA resolve guard, and retired compute shader cleanups.
