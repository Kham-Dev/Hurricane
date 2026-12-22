# Changelog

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
