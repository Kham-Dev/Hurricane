<div align="center">

<img src="docs/hurricane-logo.png" alt="Hurricane — Flower in a Hurricane" width="136" height="136" />

# Hurricane

*Flower in a Hurricane* — **A community-focused, stability-first PC build & native desktop launcher**, by **`-Kham-`**

[![Build](https://img.shields.io/badge/release-Hurricane--v89-fd74af?style=flat-square)](https://github.com/Kham-Dev/Hurricane/releases)
[![Target](https://img.shields.io/badge/target-x86--64--v3%20%2B%20PGO-6d28d9?style=flat-square)](#whats-inside-hurricane-v89)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-2563eb?style=flat-square)](LICENSE)
[![Built For Community](https://img.shields.io/badge/community%20build-with%20Google%20Gemini-14b8a6?style=flat-square)](#about-hurricane)

</div>

---

> **Legal, Asset & Zero-Donation Notice:** **This repository contains zero game files, zero keys, and zero copyrighted artwork.** You must supply your own legally obtained files. Hurricane is an independent community fork built on open-source GPL-3.0 work and is not affiliated with, endorsed by, or connected to any game developer or publisher. **Hurricane does not accept donations, subscriptions, or payments of any kind** — both for legal safety and out of principle: community modding and open-source preservation should stay free.

---

## About Hurricane

None of this exists without the people who cracked this open first — **CNF**, **Marvisak (`VIctory`)**, **Darner / TrustNo1**, **XCL**, and the entire **LarpCity** & fork community. Everything here stands on their work.

**Hurricane** exists for one simple reason: to give the community the **most stable, playable, and frustration-free PC build possible** right out of the box. Maintained by **`-Kham-`** alongside **Google Gemini** across 90 measured builds, every change is driven by real `play.log` telemetry, D3D12 profiling, and fresh PGO on real hardware — no placebo flags, no hidden visual downgrades pretending to be "FPS boosts," and no bloated wrappers.

The goal is simple: open the launcher, pick your folder, and play — with authentic console defaults, safe temperatures, clean AMD & NVIDIA support, native PC controls + automatic controller switching, and a clean, clutter-free launcher that respects both casual players and tinkerers.

*Hurricane — made for the community, with patience, care, and respect for everyone's work.*

---

## What's Inside `Hurricane-v89`

### 1. Simplified Native Win32 Desktop Launcher (`Hurricane.exe`)
Built from scratch in pure Rust + Win32 GDI/DWM (~`1.2 MB`, zero WebView/Electron overhead) in a unified **Studio Obsidian-Plum** theme matching the in-game F10 overlay:
- **Clean 5-Tab Everyday UI (`PLAY`, `GRAPHICS`, `PC SETUP`, `UPDATES & SAVES`, `MODS`):** Stripped down to the essentials so anyone can launch in seconds without walls of technical switches (`PLAY` has just 5 clean rows; `GRAPHICS` has 8 core visual rows). Flip **`Advanced Settings`** on inside `PLAY` whenever you want the opt-in **`ADVANCED`** tab (CPU compile threads, audio anti-crackle, low-latency tuning, experimental graphics, offline build rollback, and console-defaults reset).
- **Automatic Hardware Detection & Thermal Safety (NVIDIA & AMD):** Automatically hides irrelevant vendor options, configures optimal hardware paths underneath, defaults fresh installs to your exact native monitor resolution (no silent 4K supersampling on 1080p/1440p screens), caps startup shader compilation (`Cool & Balanced`) to avoid 95 °C+ CPU spikes, and automatically throttles minimized windows to ~`20 FPS` (`LARP_BG_THROTTLE=0` to disable).
- **1-Click Streaming / Recording Mode (`PLAY` Tab):** Tunes swap-chain composition, thread priorities, and Reflex GPU preemption cleanly for **Discord Clips**, **OBS Studio**, and capture overlays without starving game frames or encoders.
- **Built-In `CREDITS` View & `PC SETUP` Health Check:** One-click **`CREDITS`** button honors every upstream pioneer, contributor, fork author, moderator, and playtester; **`PC SETUP`** checks GPU drivers, pagefile, shader heap/runtimes, HAGS, shaders, and controller remappers with 1-click fixes.
- **Built-In GitHub Auto-Updater & Save-Game Safety:**
  - **1-Click GitHub Releases Auto-Updater:** Automatically checks GitHub Releases on startup (via native WinHTTP, zero bloat), shows patch notes when an update is ready, and updates `bin\larp-hurricane.exe`, runtime DLLs/shaders, and `Hurricane.exe` in-place while preserving saves and shader caches.
  - **Save-Game Snatcher & 1-Click Snapshots:** Automatically locates and migrates saves from older or alternate builds on first launch, plus one-click **Backup**, **Restore**, **Import**, and **`.zip` Export** all cleanly unified under **`UPDATES & SAVES`**.

### 2. In-Game UX & Telemetry
- **Pro `F9` Telemetry Card:** Live GPU & CPU model names, Game & System CPU %, frame-time sparkline, `1%` / `0.1%` / Longest lows (`fps` + `ms`), 2×2 VRAM pool breakdown, RAM, Shared memory, and compiled pipeline count.
- **Studio Obsidian-Plum In-Game Settings (`F10` / `View + Menu`):** Crisp live settings overlay with full keyboard, OS mouse cursor/wheel, and controller navigation across 720p–4K and 21:9/32:9 ultrawide (`MiddleLayout`), plus **`F10 → Key Bindings`** (categorized action list, interactive Keyboard & Pad views, conflict prompt, and full Primary/Secondary rebinding across contexts) while leaving the native `ESC` pause menu untouched.

### 3. Engine Architecture & Performance Overhaul (`v1` → `v89`)
- **AMD RDNA Stability, Uncapped Default & Map FPS, `F10 → Key Bindings` + Pointer Scaling, Studio Progress Banner & Fast-Turn FG Fix (`v89`):**
  - **AMD RDNA 2/3/4 Stability & Upstream GPU/Shader Hardening (`#2593`, `#6862`, `#6894`, `#6911`, `shader_replace.rs`, `host.rs`, `larp-shader`, `indirect.rs`, `draw.rs`, `dlss.rs`, `list.rs`, `byteviews.rs`, `cardmem.rs`, `heaps.rs`, `copyback.rs`, `sparse.rs`, `texheap.rs`, `apps/larp/src/pieces.rs`, `config.rs`):** Skips the 8 AMD-unstable RT walk compute replacements (`AMD_SKIP_RT_WALK_COMPUTE`), disables copy enhanced barriers and enables empty-edge joins on Windows AMD (`LARP_COPY_ENHANCED_BARRIER`, `LARP_JOIN_EDGES`), adds AMD indirect mesh-draw guards (`LARP_GUARD_MESH_INDIRECT`), guards `bvh_index_count`, hardens DLSS pre-exposure/feature-render (`#6894`), `resolve_dispatch` (`#6862`), 4 GiB byte-view limits, non-local VRAM spill caps (`#6911`), 1 s OOM heap cooldown, copyback source retention, and `dred_mode`/`feed_direct` ini persistence.
  - **Uncapped Default Frame Rate & Smooth Uncapped World Map (`frame.rs`, `mapmouse.rs`, `config.rs`):** Defaults frame-rate limit to **Unlimited** (one-time migration `fps_cap_migrated_v89` while keeping the manual FPS cap selector available), keeps the 30 FPS start/pause menu power-saver cap, and removes frame-rate/FG caps on the World Map (`gameplay_cap_for_state`).
  - **PC Controls, Categorized `F10 → Key Bindings` & Multi-Res / Ultrawide `F10` UI (`keybinds.rs`, `look.rs`, `menu.rs`, `mouse.rs`, `mousehook.rs`, `vehicle.rs`):** Adds a categorized action list + interactive Keyboard/Pad view inside `F10 → Key Bindings` (Primary/Secondary, mouse/wheel, hold/toggle, conflict prompt), restores the OS mouse cursor with full pointer/wheel navigation inside `F10`, scales `F10` cleanly across 720p/1080p/1440p/4K and ultrawide displays (`MiddleLayout`), fixes in-vehicle `Ctrl` phone exit (`WheelPhone` / `Seat::BikeDriver`), adds positional `Alt` right-stick drag (`MINIGAME_STICK`), `Tab+Q` (`LB+RB`), and defaults `lmb_melee = 1`.
  - **Studio Obsidian-Plum Shader Progress Banner (`progress.rs`, `canvas.rs`, `pipeline/make.rs`, `overlay.rs`, `locales/en.json`):** Redesigned rounded Obsidian-Plum glass banner with coral-pink accent bar and live shader count, compile rate, elapsed time, and EMA-smoothed ETA telemetry.
  - **Fast-Turn Frame Generation Flicker Fix (`dlssfg.rs`):** Lowers `DEFAULT_TURN_RESET_FRAC` from `0.12` to `0.075` so fast mouse flicks cleanly trigger `DLSSG.Reset` at higher base frame rates (`LARP_REFLEX_SLEEP=0`), eliminating fast-turn optical-flow ghosting/blur.
  - **Fresh PGO Build (`x86-64-v3`, `112.16B` Profile Counts):** Rebuilt on `Hurricane-v89` final code across `39,728` functions (`328,496` blocks).
- **Female Mirror / Makeup & Cutscene NPC Face Shader Fix (`#3260` + `#3261`), Clearer Shader Progress Labels & Fresh PGO (`v88.9`):**
  - **Female Mirror / Makeup & Cutscene NPC Face Shader Fix (`#3260` + `#3261`, `native.rs`, `lower.rs`, `bounded_scalar_reads.rs`, `by_hash.rs`, `shader_cache.rs`):** Parses `PS_CB_SHADER_MASK` (`0x13c`) so pixel shaders with non-contiguous render-target masks export compact `mrt` slots without writing garbage into skipped targets, and registers all 4 decoration-blur compute shaders (`fd67a8f1ed9dbd52` & `99c77b686a2d332c` RGBA + both previously missing RGB `dmask:0x7` siblings `a5a79f925460d149` & `b084b0f94910ed53`) for `BOUNDED_SCALAR_READS` — eliminating dark glossy/corrupted faces on `EVERYDAY` / `EVENING` makeup and cutscene NPCs (verified in-game with 0 translation errors).
  - **Clearer Startup Shader Progress Labels (`locales/*.json`, `progress.rs`):** Renames `"Compiling pipelines"` / `"Loading cached pipelines"` to `"Compiling shaders"` / `"Loading cached shaders"` across all locales.
  - **Fresh PGO Build (`x86-64-v3`, `99.90B` Profile Counts):** Rebuilt on `Hurricane-v88.9` final code across `39,652` functions (`322,721` blocks, `99.45%` count match).
- **System-Managed Pagefile Awareness, Clickable Spec Warnings & 1-Click `PC SETUP` Auto-Fix (`v88.8`):**
  - **System-Managed Virtual Memory Awareness (`setup.rs`, `render.rs`):** Eliminates false red `LOW (<48 GB!)` warnings when Windows Pagefile is `System Managed` with `>= 20 GB` free OS SSD space (showing `Auto (... GB idle)`), warns cleanly if OS drive space drops below `20 GB`, and reserves red alerts for fixed/disabled pagefiles capped below `48 GB`.
  - **Clickable Right-Card Diagnostics & 1-Click Win32 Registry `AUTO-FIX` / `CLEAN` (`main.rs`, `setup.rs`, `render.rs`):** Clicking right-card warnings (`Commit / Cache`, `Shaders & Memory`, `Resolution & Cap`) jumps straight to the matching `PC SETUP` row; adds elevated 1-click pure Win32 Registry `--fix-pagefile-auto` and `--fix-hags-on` helpers with live hardware/setup rescan (no external shell scripts), 1-click `CLEAN` for stale `shader-replace.defines`, and clearer plain-English guidance.
  - **Fresh 0-Mismatch PGO Build (`x86-64-v3`):** Rebuilt with profile-guided optimization captured on `Hurricane-v88.8` final code.
- **NVIDIA Standing-Still Ground Shadow Fix, Stock Loading Backdrop & Upstream Ports (`v88.7`):**
  - **NVIDIA Standing-Still Ground Shadow Fix & Lockstep Tile-List Sidecars (`shader_replace.rs`, `build.rs`, `by_hash.rs`, `191ecaed`/`b8f3f797`/`eae3498e`):** Eliminates the `v87` Stage-1/Stage-2 `table 0 +0x780` (`RWBuffer<float4>` vs `RWBuffer<uint>`) mismatch on NVIDIA by compiling `nvidia-float4/` sidecars (including the `88bfe4b8` `[WaveSize(32)]` ballot-reduction `eae3498e` and Blackwell `-Od` variants) selected in lockstep with `LARP_CLASSIFIER_UINT`, while preserving AMD RDNA 2/3/4 `RWBuffer<uint>` parity unchanged.
  - **Clean Stock Loading Background (`overlay.rs`, removed `loading_bg.rs`):** Removes the custom post-plane loading backdrop and `loading\native\` screen harvester so native loading screens are never zoomed or overlapped, restoring the clean stock startup/Account Picker backdrop.
  - **Upstream Ports (`#6606`, `#6492`, `#5071`/`#3064`, `#4404`) & NGX Jitter Fix:** Shares exact 16-px render-size math (`larp-core/src/upscale.rs`) between DLSS/FSR and the F10 menu while preserving Hurricane's `0.77` Ultra Quality fix; auto-recaptures the cursor after map, F10, pause, or focus loss without needing mouse movement while keeping controller handoff intact (`gameinput.rs`/`mouse.rs`); defers untouched pre-reset `heap_buffers` slots overlapping GPU-taken buffers (`pieces.rs`/`regions.rs`/`shadow.rs`/`wcheap.rs`/`draw.rs`); refines `Host::mips_send` with lazy `SEEN_MAP_THRESHOLD = 96`, `Shows`-only wave skipping, and self-copy guards (`host.rs`); fixes non-Streamline NGX FG jitter units (`dlssfg.rs`); and updates the `Ultrawide Virtual HUD (Exp.)` tooltip (`render.rs`).
  - **Fresh 0-Mismatch PGO Build (`x86-64-v3`):** Rebuilt with profile-guided optimization captured on `Hurricane-v88.7` final code.
- **MnK + Frame Generation Fast-Turn & UI Recomposition Fix, 8-Slot Copy Ring, 1000-Hz Mouse Timing & Ultrawide HUD Sync (`v88.6`):**
  - **FOV-Normalized Fast-Turn Frame Generation History Reset (`dlssfg.rs`, `manifest.rs`):** Detects rapid single-frame mouse flicks above `LARP_FG_TURN_RESET_FRAC` (`0.12` default — viewport-fraction scaled across 16:9, ultrawide, and zoomed ADS; `0` disables) and signals `reset = true` + identity camera delta on both Streamline (`DLSSG.Reset`) and NGX / FSR / MVFG so characters no longer double-expose or tear during fast mouse turns while keeping Depth of Field and Motion Blur enabled.
  - **8-Slot Depth/MV Copy Ring & Aligned Streamline Rings (`dlssfg.rs`, `slfg.rs`):** Doubles `INPUT_COPY_SLOTS` from `4` to `8`, aligns `slfg::ring_len` to `buffers + 2` (`kept_limit`), and adds `OVERWRITTEN_INPUTS` / `TURN_RESETS` diagnostics so async DLSS-G queue reads never race pipelined `CopyResource` passes.
  - **Stall-Free Streamline UI Recomposition (`overlay.rs`, `slfg.rs`, `host.rs`):** Enables `kBufferTypeUIColorAndAlpha` by default (`LARP_SL_UI=0` to opt out) and composites active F9/F10 overlay panels with premultiplied alpha and HDR10 PQ parity into the `UI` target so compass bars/icons stay sharp without F9/F10 toggle rebuild stalls.
  - **1000-Hz `mousehook` Timing & `Ultrawide Virtual HUD` UX (`mousehook.rs`, `Hurricane.exe`):** Bounds dated HID packet spans (`MAX_HID_SPAN_US = 8_000`) clamped at `self.tau`, prevents stationary `delay` ratcheting, clears `BLEND_LATCH` on uncaptured transitions (keeping `LARP_MOUSE_CAMERA_EVEN` off by default for zero added aim delay), and syncs `hud_placement = screen edges` in `settings.ini` when `Ultrawide Virtual HUD (Exp.)` is toggled.
  - **Fresh PGO Build (`61.06B` Profile Counts, `x86-64-v3`):** Rebuilt with profile-guided optimization captured on `Hurricane-v88.6` final code across `39,769` functions.
- **16 GB / Ultrawide VRAM Collapse Fix, GameSir Pad Stability, AMD Shadow Parity & `#6576`/`#6582` (`v88.5`):**
  - **16 GB / Ultrawide VRAM Collapse Fix (`sparse.rs`, `dlss.rs`, `mips.rs`, `slfg.rs`, `hw.rs`, `config.rs`, `render.rs`):** Raises `GEOMETRY_WHOLE_VRAM` from `14 GiB` to `20 GiB` so 16 GB GPUs stay on Tier-2 sparse tile-mapping; lowers default `kept_mips_mb` tiers to `1536/512/256` and omits `LARP_KEPT_MIPS_MB` on `auto` for Balanced/Low-VRAM rigs so DXGI-budget scaling governs (`Auto (DXGI)`); drains FG resources (`dlssfg::before_reset`, `slfg::before_reset`) and trims kept mips (`mips::trim_on_reset`) on every `dlss::resetting()`; omits `DLSSG_RETAIN_RESOURCES_WHEN_OFF` when FG is off, resetting, or after `RESULT_WARN_OUT_OF_VRAM` (`code=39`); adds `5120×1440` preset and opt-in `Ultrawide Virtual HUD (Exp.)` (`LARP_EXPERIMENTAL_VIRTUAL_HUD=1`).
  - **GameSir Controller Disconnect-Loop Fix & `#6582` (`sdl.rs`, `gameinput.rs`, `drop_pause.rs`, `mouse.rs`):** Restores the upstream 3-hint SDL3 baseline while respecting user `SDL_*` env vars, adds `LARP_PADS=xinput` / `LARP_SDL=0` direct native XInput bypass, ports `DropPause` (`#6582`), and adds 150 ms hiccup / 500 ms disconnect grace windows to motion-based KB+M handoff.
  - **AMD 16×16 Black-Spot Shadow Mitigation (`191ecaed66eea3b1.compute.hlsl`, `setup.rs`, `config.rs`, `render.rs`, `settings.rs`):** Restores the bit-exact `ac3d2108` `CS_ShadowRenderTiledCascades` replacement across all 4 `.dxil` variants, adds the `PC SETUP` Shadow & TAA health check + one-click reset for risky `settings.ini` overrides (`taa=0` with FSR/DLSS, `directional_screen_space_shadow_quality > 0`, `rt_directional_shadows`/`rt_local_shadows` = `high`/`ultra`), and expands F10 warnings.
  - **Upstream Ports (`#6576`, `#6640`) & Doc Cleanup:** Ports `cullfirst.rs` to protect dependent depth-pyramid and culling pipelines from skip lists and first-draw budget drops, preserves warm pipeline manifests across runtime knobs (`manifest.rs`), and removes obsolete `.bat`/Defender references from docs.
  - **Fresh 0-Mismatch PGO Build (`124.66B` Profile Counts, `x86-64-v3`):** Rebuilt on `Hurricane-v88.5` final code across `39,765` functions.
- **DLSS Ultra Quality Blackscreen Fix & Streamline DLSS-G HUD-Less Tagging (`v88.4`):**
  - **Fix `DLSS Ultra Quality` (`0.77x`) Black Screen on NVIDIA (`dlss.rs`):** Maps `0.77` (`Ultra Quality`, e.g. `1968×1104 → 2560×1440`) to NGX `MaxQuality` (`2`) instead of the unimplemented NGX enum `4` (`UltraQuality`) that caused `0xBAD00010 (UnsupportedParameter)` black screens when creating the DLSS feature.
  - **Clean HUD & Prompts Under Streamline DLSS Frame Generation (`#3369` — `slfg.rs`, `slfg/abi.rs`, `hudless.rs`, `host.rs`, `Hurricane.exe`):** Enables `LARP_FG_HUDLESS=1` on Streamline DLSS-G, draws the pre-HUD capture through the exact same `planes::record` pass as the back buffer (matching exposure, letterboxing, and HDR10 pixel-for-pixel) into a `buffers() + 1` ring, and tags `kBufferTypeHUDLessColor` (with null-tagging whenever absent; separate UI recomposition is opt-in via `LARP_SL_UI=1` to avoid `~300 ms` Streamline rebuild stalls when opening `F10`).
  - **Ultrawide / Letterbox Motion-Vector Extent & GPU-Timeline Lifetime (`slfg.rs`):** Tags `kBufferTypeBackbuffer` with the active aspect viewport (`picture_in`) so letterboxed/pillarboxed Streamline DLSS-G frames stop producing edge halos, and holds tagged inputs across `buffers() + 2` presents with `host::retire` cleanup.
  - **Fresh 0-Mismatch PGO Build (`x86-64-v3`):** Rebuilt on `Hurricane-v88.4` final code with `0` LLVM profile hash mismatches. Zero shader/pipeline cache rebuild.
- **Upstream Transient GPU Data-Corruption Fixes & Fresh 0-Mismatch PGO (`v88.3`):**
  - **Hold Freed Buffer-View Host Slots Until Pool Return (`#6652` — `descriptor.rs`, `descriptor/host.rs`, `draw.rs`):** Adds lock-free `buffer_held` protection across `HostHeap::make_from` and all `draw::State::heap_buffers` mirror paths so freed buffer-view descriptors, `SLOT_STRIDES`, and `picks` entries stay intact while in-flight GPU submissions can still index them, and cleanly clear once `slotfree` returns the slot.
  - **Refresh Format-Aliased Textures After Source Writes (`#6697` / `#6694` — `host.rs`, `texture.rs`):** Tracks per-list `write_epoch` and `AliasCopyState` across `HostList::uses` and `HostList::stated` so an intervening SRV read no longer masks a prior source write and leaves stale frame pixels in format-aliased views.
  - **Reject Unsafe Taken-Range Shadow Fallbacks (`#6706` — `host.rs`, `regions.rs`, `shadow.rs`):** Clamps loose WC shadow windows outside `Owner::Taken` GPU buffers, refuses new fallback windows over taken ranges, and guards unowned window copies via `regions::guard_not_taken` + `copy_mapped_unowned` so CPU shadow copies never read stale bytes from GPU-owned buffers.
  - **Fresh 0-Mismatch PGO Build (`x86-64-v3`):** Rebuilt on `Hurricane-v88.3` final code with `0` LLVM profile hash mismatches. Zero shader/pipeline cache rebuild.
- **Fresh 0-Mismatch PGO, Vendor-Gated GPU Barriers, Zero-Stall Async `F10` Painter & True Borderless Fullscreen (`v88.2`):**
  - **Fresh `184.75B`-Count 0-Mismatch PGO Build:** Rebuilt on `v88.2` final code with `0` LLVM profile hash mismatches across `39,423` functions (`x86-64-v3`). Zero shader/pipeline cache rebuild.
  - **Vendor-Gated Pre-RT & `SYNC_NONE` GPU Barriers (`rt.rs` + `barriers.rs`):** Gates `v88`'s pre-decoder / first-instance global `NULL` UAV drains and `v87`'s non-twin defined `SYNC_NONE` widening to AMD hosts (`host_is_amd()`), preserving 100% of AMD RDNA stability fixes while restoring full NVIDIA RT/pass overlap (`depth_unordered` depth-to-UAV twins remain protected on all GPUs).
  - **Off-Present-Thread Async `F10` Overlay Painter (`overlay.rs` + `look.rs`):** Moves `F10` software rendering and upload-buffer copies onto a dedicated `"larp-overlay"` background thread with pending-job coalescing, `O(1)` ready-buffer swap on `Present`, cached backdrop scrim/palm silhouettes, dirty-tracked `GdiFlush`, and row-major fixed-point spans — eliminating `~100 ms` `Present` spikes & Streamline frame-timer resets while navigating `F10`.
  - **True Exact Borderless Fullscreen & VRR in Streaming/Recording Mode (`Hurricane.exe`):** Stops `capture_mode = 1` from forcing `LARP_BORDERLESS_COMPOSED=1` (1 px-short window that kept the Windows 11 taskbar visible) or `LARP_NO_TEARING=1` (`tearing=false`), preserving exact native borderless fullscreen, Hardware Independent Flip / MPO Direct Flip, and G-SYNC/VRR while keeping Capture Mode's Reflex sleep pacing and normal worker priorities for Discord/OBS.
- **Zero-Cache-Rebuild Hotfix: Uncapped `0x660` Clock, Late-Frame Pacer Fix, `144/165/240` Caps & Fast `F10` Menu (`v88.1`):**
  - **Decoupled Title Clock (`0x660`) & Auto-Migration From `v87`:** Always unlocks the title's internal `video.frameRateLimit` (`0x660`) to `60` under **`Default (Unlimited)`** and caps `>= 60` (fixing `Default` reverting to console `30` / `Title (30)`), applies live `F10` cap changes immediately in `asking()`, auto-migrates legacy `v87` `frame_rate = 60` to **`Unlimited`** once (`fps_cap_migrated_v88`), and expands cap choices to **`Unlimited / 30 / 40 / 45 / 60 / 90 / 120 / 144 / 165 / 240`**.
  - **Zero Late-Frame Penalty Sleep & Fast `F10` Menu (`look.rs` + `overlay.rs`):** Fixes `compute_gameplay_target_ns()` so slow/hitched frames wake immediately (`0 ms` extra penalty sleep), caches `F10`'s GDI probe once, ports `#5165` row-copying + fast opaque span fills + branchless word-at-a-time `to_rgba()`, and eliminates the redundant multi-million-pixel `rgba → rgb` copy on the `Present` thread (eliminating `130–160 ms` `F10` Streamline stalls). Zero shader/pipeline cache rebuild.
- **Cross-Vendor Stability, Performance, AMD Wave64/RDNA2 Parity & FG-Aware Frame-Rate Caps (`v88`):**
  - **Frame-Gen-Aware Display-FPS Cap (`Unlimited / 30 / 40 / 45 / 60 / 90 / 120`):** Fixes the bug where setting `60` was skipped (`active_cap < 60`) and where Frame Generation doubled past the cap (e.g., `~35` base -> `~70` displayed with FSR 2×). Now paces displayed frames accurately across both native rendering and FSR/DLSS `2×`/`3×`/`4×` Frame Generation (`F10 → Frames` + `Hurricane.exe → GRAPHICS`).
  - **Core D3D12 / Ray-Tracing / Async Stability (`#6494`, `#6491`, `#6653`, `#6533`, `#6531`, `#6493`, `#6369`, `vodka-rdna` RT sync, `Legend` trail map):** Bounds `GetCopyableFootprints` & depth/stencil planes, retires staged descriptor views cleanly on resource release, wires CPU-watch writes into `heapfeed::layer_wrote`, guards self-copy / `ClearDepthStencilView` / `ExecuteIndirect` / `ResolveQueryData` edges, sanitizes sampler `BorderColor` & `D3D12_OPTIONS19` aniso point-mip support, fixes zeroed `XAsyncBlock` reuse, bounds RT AS builds with deferred in-place TLAS slot swaps & pre-decode AMD UAV barriers, and splits `TrailMapBlitBlurCombineFade` (`0f303afc7d91c03a`) cleanly.
  - **AMD RDNA 2 / 3 / 4 & Startup Hardening (`LARP_HEAP_NONUNIFORM`, `Legend` Wave64 `half_sum`/`fsrc`, `0x73F0`, `0aa7934094794dbf`, `LARP_TILES_AFTER_COPIES`, early low-4GiB cushion, FSR aliased barrier fix):** Marks RDNA 2 `0x3e28ebd6128bd351` divergent heap handles nonuniform by default, widens Wave64 `half_sum` + `MASK_ELSEWHERE` (recovering 4 previously dropped AMD Wave64 compute shaders), fixes Wave64 `fsrc`/`v_fmac` `uniform_rfl` Case 2B, classifies RX 7600M XT (`0x73F0`) as RDNA 3, restricts `0aa7934094794dbf` to Wine/RADV portable heaps, orders sparse geometry tile updates after copy-queue uploads, reserves the low-4GiB VA cushion before loading mods, and fixes FSR aliased-resource barrier ordering.
  - **Performance & Load-Time Wins (`#6433`, `#6453`, `#6555`, `#6611`, `#6458`, `#3426`, 4K `F10` Scrim):** Creates owned-copy slab heaps outside the slab mutex, eliminates per-list draw-counter atomic false sharing, adds AVX2 streaming WC reads (`_mm256_stream_load_si256`) for tight mip uploads, defaults DLSS to Preset K on RTX 20/30 (Preset M on Ada/Blackwell), keeps world-load pipelines warm with commit-headroom caps (`LARP_KEEP_WORLD_LOAD`), batches phi retries in shader lowering, and uses integer fixed-point stepping for the 4K `F10` background scrim.
  - **Input & Crash-Diagnostics Polish (`#6508` + `Hurricane.exe`):** Prevents controller-opened maps from popping the Windows OS cursor (`mapmouse.rs`/`mouse.rs`), and adds clear crash-banner diagnostics for `0x80000003` low-4GiB exhaustion, D3D12 init/Enhanced Barriers errors, and missing runtime DLLs.
- **AMD RDNA 2 / 3 / 4 Stability, Frame-Gen Retirement & Visual Parity Overhaul (`v87`):**
  - **Fix `v83` AMD `0x887A0006` Raw `live_quads` Regression & Port `kills_go_on` (`larp #3535` / `vodka-rdna`):** Disables raw `live_quads` (`isHelperLane` + quad-all-dead early branches) across **100% of pixel shaders on Windows AMD**, runs safe `without_live_quads` on **RDNA 2 (RX 6000)** by default, and runs `kills_go_on` (minus the 5 verified `amdxc64.dll`-crashing exclusions) on **RDNA 3 (RX 7000)** & **RDNA 4 (RX 9000)** (`LARP_KILLS_GO_ON` override).
  - **Defer GPU Resource Retirement During Frame Generation (`origin/main #6189`):** Tracks Frame Generation `run_own` command lists as real graphics flights in submission order and caps cross-queue flight scans to committed fence marks so title textures/heaps cannot retire while FSR/DLSS Frame Generation is still reading them.
  - **Tiered AMD `FAST_FP` (`0x19` Safe on RDNA 2/3, `0x1f` + Guarded `fast_legacy_mul=1` on RDNA 4) + Hardware `lower.rs` Fast Paths:** Matches `vodka-rdna v1.4.0` — enables hardware `FMax`/`FMin`, 1-op `legacyF32ToF16` (fixing `v85`'s `f16_bits_rne` + `0x1f` conflict on RDNA 4), `med3` clamp/saturate, and `trig_turns` on Windows AMD (`0x19` without `nnan`/`ninf` on RX 6000/7000; `0x1f` + finite-guarded `fast_legacy_mul=1` on RX 9000; `Off` on Wine/RADV and NVIDIA; override with `LARP_AMD_FAST_FP=0|safe|1`).
  - **Skip 7 NVIDIA-Authored `[WaveSize(32)]` Compute Replacements on AMD + Sync Upstream Shaders:** Automatically skips Hurricane's 7 NVIDIA-only Ampere compute replacements (`0908c3a8`, `2dc364df`, `34fb51b8`, `940c2635`, `a25ed0e3`, `b1317a69`, `f0c91b4d`) on AMD hosts so AMD runs verified translated DXIL (`LARP_AMD_EXTRA_REPLACE=1` to opt in; NVIDIA keeps all 7 active), restores upstream `eae3498e` (`#6164`), `191ecaed` (`#6313` `RWBuffer<uint>`), and `0aa79340`.
  - **Additional AMD/Upstream Fixes:** Ports `PR #1026` AMD repeated-branch threading (`opt.rs`), `SLOT_STRIDE_CBV` for live CBV slots (`descriptor/host.rs`), RDNA 3 breakable-glass prepass (`cad3ecfdcdcf2a7d`), `after_side` (`SyncAfter = NONE` Debug Layer ID 1417 barrier fix), `VODKA #902` Ultra GI reflection LDS widening (`71883e40`, `34992f2b`, `63381c32`, `ff6fdf23`), and gates `LARP_CLASSIFIER_UINT` to AMD by default (keeping RTX 5060 tiled shadows safe). AMD shader caches rebuild once cleanly; NVIDIA keeps all 7 fast compute replacements.
- **Native Render Scale by Default (`v86`):** The `F10` **Render scale (title's)** option now defaults to **1/1 of the output, i.e. native at your desktop resolution** (shown as `Default (1/1) · 2560 × 1440`), instead of the console's soft `2/3`. Any scale you pick still wins. Zero shader/pipeline cache impact.
- **AMD RX 9000 (RDNA 4) Sky-Edge Fix: Full Fast Float Math by Default on RX 9060 XT / 9070 XT (`v85`):**
  - **Blocky squares along power lines, hair, palms & poles against the sky + coloured cloud spots on RDNA 4:** RX 9060 XT / 9070 / 9070 XT (Navi 44 `0x7590`-`0x759F`, Navi 48 `0x7550`-`0x755F`) now translate with LLVM `fast` (`0x1f`) flags on plain f32 arithmetic and host IEEE products for the legacy multiply family (`LARP_FAST_LEGACY_MUL=2`), matching the configuration `vodka-rdna` #58 confirmed fixes the identical artifact on an RX 9060 XT. Position, clip/cull & depth output cones, every NaN/Inf test cone, `fdiv` and ops on possibly non-finite values stay strictly IEEE-exact.
  - **Switch:** `LARP_AMD_FAST_FP=0` turns it off, `=1` forces it on any AMD card. NVIDIA, Intel and RDNA 2/3 translations and shader caches are **unchanged** (no rebuild); RDNA 4 shader caches rebuild once.
- **Zero-Cache-Rebuild Hotfix: `Upscaler = Off` Startup Crash Fix, Faster Shader Preload & AMD Launcher Polish (`v84`):**
  - **Fix `0xC0000005` Startup Crash With `Upscaler = Off` (`crates/larp-gpu/src/dlss.rs`):** Initializes `OWN_TAKEN` with a `NOT_TAKEN` sentinel (matching `TAKEN`) and latches it on startup `own_sizes()` so `upscaler = off` + native `scaling_mode = 1/1` no longer triggers a spurious Frame-0 `g_frame_reset_request` before the title's init table populates its render pools (`+0xbfb84c`). Live F10 render-scale changes continue to trigger frame resets cleanly.
  - **Faster Auto-Scaled Startup Shader Compilation (`Hurricane.exe`):** Leaves `LARP_PRELOAD_THREADS` unset under default **`Auto · Fast & Safe`** so `larp-gpu`'s RAM-, CPU-, and GPU-aware scaler uses up to **12 threads on 32 GB NVIDIA** (up from 8), **16 threads on 64 GB NVIDIA**, **8 threads on AMD RDNA 2/3** (up from 6 on 6-core CPUs), and strictly respects the **4-thread safety cap on AMD RDNA 4 (RX 9060/9070)** and **16 GB RAM PCs**.
  - **Accurate Crash Classifier & AMD HAGS Check (`Hurricane.exe`):** Stops `diagnose_exit_text` from falsely reporting `"GPU driver fault"` whenever the normal startup `INFO` line mentions `amdxc64.dll` crash-guard status, and treats unset Windows `HwSchMode` (`None`) on AMD as green `OK` (`Optional (Windows default)`). Zero shader/pipeline cache invalidation vs `v83`.
- **AMD Cloud, Sky & Volumetric Shader Accuracy Pack (`v83`):**
  - **2×2 Quad Thread Mapping & Divergent Active-Pair Gradient Guard (`CS_ApplyCombinedDeferred` `57724872`, Heat Haze `731a3917` & 2D Compute `image_sample*`):** Fixes linear `(f%8, f/8)` compute thread ordering (which previously computed `ddy = 2 × ddx`) into exact 2×2 quad layout `(qx<<1 | (f&1), qy<<1 | ((f>>1)&1))` and guards divergent `sampleGrad` lane reads with `waveActiveBallot(true)` active-pair fallbacks so inactive AMD RDNA lanes (`ds_bpermute_b32 -> 0.0`) cannot blow out cloud-edge/fog gradients into blocky violet/purple artifacts.
  - **Targeted AMD `NoLiveQuads` Allowlist (5 Known Unsafe Shaders Instead of Global Disable):** Restores `quadReadLaneAt` / whole-quad pixel derivatives across ~3,400 alpha-tested & sky pixel shaders (including `47ec43235084505f`) on Windows AMD while still excluding the 5 verified `amdxc64.dll`-crashing hashes.
  - **`[WaveSize(32)]` Volumetric Replacements & `amdxc64` Negated-Branch Elimination:** Pins the 4 volumetric compute replacements (`13698681`, `6871d6e4`, `926c46ba`, `a10179ab`) to `[WaveSize(32)]` (keeping exact integer f16 rounding), folds `br (xor c, true)` into swapped branch targets across all emitted DXIL, keeps `nonuniform` heap handles intact on AMD Wave64 (`!host_is_amd()` in `split_join`), aligns the 3 sun-shadow tile list replacements (`191ecaed`, `b8f3f797`, `eae3498e`) to `RWBuffer<uint>`, preserves heap index kinds across `FOLD`, applies cube `_cl` least-mip clamps, and adds `Rule::WaveWide` for `26206188` & `eb9a057a`. Affected shader caches rebuild automatically on update.
- **Zero-Config Native PC Controls, Hold-LMB Mouse Flight & Instant Controller Auto-Handoff (`v82`):**
  - **Natively ON Out of the Box (Zero Launcher Toggles Required):** Keyboard driving (`W/S` gas & brake, `A/D` steer, `Space` handbrake on land, `Space` jump on boats), progressive smooth keyboard steering (`120 ms` ramp), `auto` vehicle camera free-look (1.5 s hold after mouse move), and Classic PC aircraft flight keys (`W/S` throttle, `A/D` yaw, `Num8/5` or `I/K` pitch, `Num4/6` or `J/L` roll, `Space` fire, `G` gear) are all natively enabled by default in the engine — with zero launcher toggles needed.
  - **Native Hold-LMB Mouse Flight (Pilot Seat):** While flying planes or helicopters on PC, hold **Left Mouse Button** and move the mouse to steer pitch & roll smoothly (without jamming throttle), then release LMB to immediately orbit the camera freely — works simultaneously alongside `W/S`, `A/D`, Numpad, and `I/J/K/L` (and still respects any custom `flight_fire = Mouse1` bind or full-time `flight_mouse` in `F10`).
  - **Instant Seamless KB+M ↔ Controller Hot-Switching (`LARP_CONTROLS=auto`):** Pick up an Xbox, DualSense, or DualShock controller anytime and control switches immediately with controller prompts and hidden cursor; set the controller down and press any key or sweep the mouse (`>= 12 px`) and control + mouse camera capture hand right back to PC with **0 ms dead wait** and **no extra click required** (while ignoring tiny desk bumps and never stealing capture while a controller stick/button is actively held).
  - **Simplified `Hurricane.exe` Launcher UI:** Streamlined from 7 crowded tabs and ~48 rows down to **5 clean tabs** (`PLAY`, `GRAPHICS`, `PC SETUP`, `UPDATES & SAVES`, `MODS`), removed redundant button rows and error-prone hardware/control toggles, tucked power-user settings cleanly behind **`PLAY → Advanced Settings`** (`ADVANCED` tab), and added a clean `Controls: Native PC KB+M & Controller (Auto)` summary indicator.
- **Complete PC Controls, Aircraft Flight & Visual `F10 → KEYS` Rebinding Overhaul (`v81`):**
  - **Visual In-Game `F10 → KEYS` Tab With Live Rebinding (`#3637`):** Adds a dedicated **`KEYS`** tab inside the Obsidian-Plum `F10` menu showing a live controller diagram across all 8 gameplay contexts (**On Foot, Aiming, Melee, Land Vehicles & Boats, Aircraft, Bicycles, Swimming, Parachute**) with every active PC keycap displayed and instant 1-key / 4-key live rebinding (`Enter`) plus single-slot reset (`Space`).
  - **Live Mouse Flight (`flight_mouse`) & Aircraft Controls Polish:** Exposes **Mouse Flight (Planes & Helis)** directly in both **`Hurricane.exe → PLAY`** and **`F10 → Controls`** (takes effect immediately, works across all profiles) alongside built-in Classic PC flight keys (`W/S` throttle, `A/D` yaw, `Num8/5` or `I/K` pitch, `Num4/6` or `J/L` roll, `Space` fire, `G` gear).
  - **Progressive Smooth Keyboard Steering (`#4329`) & Live Keyboard Driving (`#1893`):** Exposes **Smooth Keyboard Steering** (`smooth_steering`, 120 ms progressive attack ramp + faster self-centering so `A`/`D` taps don't snap straight to full lock at highway speed) and makes **Keyboard Driving** toggle live with zero restart — synced both ways between `Hurricane.exe` and `F10` (`controls.ini`, zero cache rebuild).
  - **Boat `Space = Jump` Fix (`#1954`), Hitch-Proof KB+M Input (`7b047157`), Coherent Raw Mouse (`#6003`), Cursor Clip Recovery (`#3189`) & Two-Stick Puzzle Drag (`#4189`):** Preserves `Space` jump on boats, queues rapid key taps / clicks / scroll notches across busy frames, packs `dx`/`dy` into one atomic word, automatically restores lost Windows cursor clips on multi-monitor / notification focus steals, and lets two-stick hotwiring hold the first stick while moving the newest drag.
- **Display-Adaptive In-Game & Launcher Resolution (`v80`):**
  - **Zero Accidental 4K Supersampling (`larp-hle` + `F10` + `Hurricane.exe`):** When `resolution = default` (including fresh runs, older `settings.ini` files, or after hitting **Reset to Default** in `F10`), the engine automatically queries your physical display via `EnumDisplaySettingsW` (DPI-independent) and adapts to the highest supported resolution that fits your monitor (`1920×1080` on 1080p, `2560×1440` on 1440p, `3440×1440` on ultrawide, `3840×2160` on 4K) instead of silently rendering Xbox Series X 4K.
  - **Display-Filtered Resolution Pickers (`F10` & `Hurricane.exe`):** Automatically hides `3840×2160` (and other resolutions larger than your monitor) from both the in-game `F10` Resolution list and the `Hurricane.exe` Graphics Resolution picker, and updates `F10`'s Upscaler Quality render-size previews to match your real display resolution.
- **Fresh Zero-Mismatch PGO Build & Landing Screen Polish (`v79`):**
  - **Fresh Real-Gameplay PGO Profile (`x86-64-v3`):** Re-profiled from scratch on `v79` across live driving, combat, explosions, World Map, and `F10` sessions — reclaiming all `366` previously hash-mismatched `larp-gpu` functions for lower CPU frame-prep time and tighter `1%` / `0.1%` lows.
  - **Cleaner Landing Screen Prompt (`xuser.rs`):** Renamed the offline local landing prompt from `PLAYER` to **`PLAY`** (`XUserGetGamertag`) while keeping `XUID` (`0009000000000001`) and all save paths 100% untouched.
  - **Automatic Game Folder Detection (`Hurricane.exe`):** Automatically locates `game_scarlett_master.exe` on startup, `RE-SCAN PC`, and parent-folder `BROWSE` picks.
- **Native `PC SETUP` System Health-Check Tab & Update-Ready Patch Notes (`v78`):**
  - **Built-In `PC SETUP` Diagnostics Tab (`Hurricane.exe`):** Live, vendor-adaptive system health checks with color-coded `OK` / `WARN` / `FIX` pills, a live tab status dot, and 1-click fixes — inspects GPU driver version (NVIDIA GeForce / AMD Adrenalin / Intel), Windows Pagefile mode & commit headroom, NVIDIA Shader Cache Profile (or AMD FSR + `amdxc64.dll` Anti-Lag 2 readiness on AMD — zero NVIDIA clutter), Hardware-Accelerated GPU Scheduling (HAGS), Game Files, Hurricane Shader Replacements (flags stale `shader-replace.defines` or foreign packs), running Controller Remappers (`DS4Windows`, `reWASD`, `JoyToKey`, `x360ce`, `BetterJoy`, `DSX`, etc.), and RAM / free disk space / core DLLs, plus a **`RE-SCAN PC`** button.
  - **Automatic Update-Ready Patch-Notes Dialog:** Pops up scrollable GitHub release notes with **`UPDATE NOW`** / **`GITHUB`** / **`LATER`** actions whenever a newer release is available.
- **Smoke/Fire VFX Pop-in Fix, Native Crispness (`Upscaler = Off`), AMD Crash/Hang Hardening & Launcher Updates UX (`v77`):**
  - **Heavy-Action Smoke & Fire Plume Pop-in Fix (`CS_Visibility` Wave32 `Rule::LanePairs` + `IDLE_LDS_READS`):** Fixes the NVIDIA Wave32 inter-warp atomic ordering race in `ptfx` `CS_Visibility` (`0x369cbe906ea72764`) where two 32-lane warps interleaved emitter sort keys (`LDS[2]`) and particle slice offsets (`LDS[3]`) in different orders during 3+ vehicle explosions, causing giant smoke plumes to pop in and out. Compiles `CS_Visibility` into one single 32-thread host wave (`0` LDS-meeting barriers) with clamped idle-lane LDS reads.
  - **Native Full-Resolution Rendering When `Upscaler = Off` (`#5288` + Launcher Auto `1/1`):** Fixes blurry 2/3-scale console TAA2 when disabling DLSS/FSR/FrameGen so `Upscaler = Off` renders cleanly at `1/1` native resolution on both AMD and NVIDIA.
  - **AMD First-Mission Driver-Crash, GPU-Hang & Descriptor-Safety Suite (`#6324`, `#6367`, `#2187`, `#6285`, `#6131`, `#5604`, `#4114`, `#6294`, `#6328`, `#6436`):** Binds zeros for unset root views/heap tables with VB/IB clamping, retries tail zero-buffer allocations under pressure, holds freed descriptor slots until GPU fences clear, synchronizes deferred rect copies with piece release, runs one-wave loop-barrier compute shaders as lane pairs, fixes lane-pairs conditional ballot extracts & `WAVE_READ_AT` mod-64 wrapping, preserves `EXECZ` scalar joins/barriers, includes `v_permlane` in `console_lanes`, and reads live `t253` raw-view shifts.
  - **Clearer Launcher Updates UX (`Hurricane.exe`):** Renamed the updates/saves tab to **`UPDATES & SAVES`** and added an always-visible clickable **`UPDATES`** pill in the top header bar.
- **Zero-Cache-Invalidation Stability, Power/Thermals, GPU, Input & 8 GB VRAM Polish (`v76`):**
  - **Automatic 30 FPS Menu, Loading & Pipeline-Warmup Power Saver (`LARP_MENU_FPS_CAP`, default `30`):** Automatically caps base frame rate to `30.0 FPS` during shader/pipeline warmup (zero slowdown to background compiler workers), Account Picker, loading screens, and the native `Start`/`ESC` Pause Menu — while keeping the **World Map (`60+ FPS`)**, in-world shops, `F10` over live gameplay, and gameplay untouched (`<=4 ms` wake slices on resume; `LARP_MENU_FPS_CAP=0` to disable, or set `15..240`).
  - **Mouse Radial Weapon Wheel Overhaul (`#3890`):** Replaces velocity-decay stick emulation on the weapon / equipment / radio wheel with a positional unit-disc selector that holds your chosen slot cleanly while resting the mouse and glides smoothly around all sectors — works under both `direct` and `stick` camera modes.
  - **8 GB GPU Alias-Pool Edge-Outline Fix (`#1816`, `@hasmangreg` / `funk-larp`):** Constrains alias-pool resource overlaps strictly to the exact bytes shared on the console, eliminating purple/colored object edge outlines on 8 GB cards.
  - **Queue `PresentX` Wait Scope (`#6286`), Lock-Free GPU Memory Release (`#6276`) & Batched Idle Shadow Pruning (`#6291`):** Scopes `PresentX` forced-wait overrides strictly to the presenting queue so background compute/copy queues keep honoring their fences and memory waits; drops replaced D3D12 slab heaps outside `SLABS` locks; batches idle shadow retirements in 16 MiB chunks without holding `LOOSE` during memory queries.
  - **ADS Streaming & Multi-GPU Resilience (`#5698`, `#6005`, RDNA 4):** Deduplicates mirror handles per drain, zeroes pooled mip destination tails, caps default DirectStorage decompression workers to 2 on `<=12`-thread non-hybrid CPUs, adds automatic fallback to unreplaced shader translations if any driver refuses a replacement PSO on a healthy device (`#6005`), and tightens default warmup workers to 4 on AMD RX 9000 / RDNA 4 (`0x1002:0x75xx`) to prevent `amdxc64.dll` parallel compiler hangs.
- **Live F10 FPS Cap, Live Depth of Field Toggle, 1000-Hz Raw Mouse & Audio Anti-Crackle Overhaul (`v75`):**
  - **Live In-Game F10 FPS Cap (`#3563`):** Changing `Frame rate limit` (`Off`, `20`, `30`, `40`, `60`) in `F10 → Frames` now applies **immediately without restarting**, and explicit sub-60 caps (`30` / `40` FPS) properly pace frames even when `LARP_UNLOCK_FRAME_WAIT=1` is active (ideal for locking base FPS to a rock-solid 40 FPS under 2x Frame Generation).
  - **Live In-Game & Launcher Depth of Field Toggle (`depth_of_field = on/off`, ported from `fixafail/Legend` `453b50ef` + live restore):** Toggling **Depth of Field** in `Hurricane.exe` (**Graphics**) or `F10 → Display → Effects` applies and restores `CDepthOfField` live with zero restart, letting players eliminate heavy foreground ADS blur over the character that causes optical-flow wobble with Frame Generation.
  - **Dedicated 1000-Hz Raw Input Mouse Thread & GPU Stutter Fixes (`fixafail/Legend` `545d776f`, `ef1bfef5`, `ff73be94`, `4f382150`):** Polls USB HID mouse packets on an isolated `TIME_CRITICAL` thread with immediate timestamping into Hurricane's even-clock hand-out (`#3706`), moves mipmap read-buffer allocation off the render thread, defaults `LARP_SEND_AS_PREPARED` off, caches DXGI `AdapterInfo`, and throttles PSO commit-headroom polling.
  - **Binary-Verified Audio Anti-Crackle Overhaul (`fixafail/Legend` `45a628a0` + `053771d5`):** Configurable **Audio Buffer** (`Default` / `Low` / `Normal` / `High` / `Safe`) in `Hurricane.exe` (**Engine**) and `settings.ini`, MMCSS `"Pro Audio"` + EcoQoS opt-out on audio/XMA threads, non-blocking `RwLock` audio heap with auto-locked small DMA rings (`<=4 MiB`), non-blocking haptics try-lock, and `LARP_DSP_REVERB` control.
- **First-Class AMD Anti-Lag 2, Stutter & FSR Native/Ultra Quality Overhaul (`v74` / `v74.1`):**
  - **Official AMD Radeon Anti-Lag 2.0 DX12 SDK Integration (`amdxc64.dll` `IAmdExtAntiLagApi`):** Replaces NVIDIA Reflex on AMD GPUs with AMD's official low-latency driver pacer before each game tick (`Update`), end-of-frame rendering signal (`MarkEndOfFrameRendering`), and FSR Frame Generation interpolated-frame tagging (`SetFrameGenFrameType`). Configurable in both `Hurricane.exe` (**Engine → AMD Anti-Lag 2**) and in-game (`F10 → Frames → AMD Anti-Lag 2`).
  - **Zero NVIDIA Clutter on AMD & Intel:** Automatically hides NVIDIA Shader Heap, NVAPI CVV, Streamline pacing, MFG Unlocker, DLSS Ray Reconstruction, DLSS upscaler/FG choices, and Reflex Boost from both `Hurricane.exe` and the in-game `F10` menu (Studio & Classic styles) when running on AMD or Intel hardware.
  - **Pipeline Priority-Inversion Freeze Fix & AMD 2x FG Midframe Pacer:** Deserializes already-warmed disk-blob graphics pipelines inline (`~0.4 ms`) instead of stalling behind `HIGHEST` game threads, raises pipeline worker priority inheritance to `THREAD_PRIORITY_HIGHEST`, enforces `frame_generator = fsr` on AMD (eliminating stale `mvfg` warp), and defaults the 2x FG midframe pacer ON for AMD & Wine (`LARP_FG_MIDFRAME=0` to disable).
  - **FSR Ultra Quality, Native AA Crash Hardening & High-Res Guards:** Monotonic 6-tier quality list (`Native AA` → `Ultra Quality` → `Quality` → `Balanced` → `Performance` → `Ultra Performance`) with exact 16px-aligned pixel dimensions (`1920×1072`, `1472×832`, etc.) visible without cropping in Launcher & F10; global FidelityFX lifecycle serialization (`ffx::lifecycle_lock()`), pre-dispatch D3D12 texture/context bounds validation, clean pre-reset FG teardown (`dlssfg::before_reset()`), automatic `4.x → 3.1.6` FSR/FSR-FG provider fallback (`LARP_FSR_VERSION` / `LARP_FSR_FG_VERSION`), upstream `#6127` (`4096px` lighting tile cap) & `#716` (`SPLIT = 4` indirect dispatch for >1440p/4K Native), plus full `stdout` user-path privacy redaction.
- **Shadow Stability, Capture & Boot Cache Fixes (`v73`):**
  - **6 Upstream Shadow-Popping Fixes (NVIDIA & RT):** Fixes foliage/fence tiled cascade shadow popping on NVIDIA wave32 (`#5601`), clamps negative `TMin` across ray-traced shadow shaders & DXIL replacements (`#3586`, `#4871`), fixes subnormal ray extent ordering (`#4550`), fixes `WaveActiveBallot` local-shadow denoise drops (`#3958`), and corrects NVIDIA sun-shadow min/max mip 1-texel offset (`#4426`).
  - **Experimental DLSS Ray Reconstruction (`LARP_RR=1`, NVIDIA RTX):** Opt-in toggle under **Graphics** in `Hurricane.exe` (and `F10` → Picture) that routes ray-traced reflections & shadows through NVIDIA NGX `SuperSamplingDenoising` (`bin\dlss\nvngx_dlssd.dll`, ported from PR `#930` / VODKA) to reduce RT reflection shimmer while keeping DLSS SR warm for seamless cutscene fallback.
  - **Discord / OBS Hook Stall Prevention:** Runs normal gameplay `heap_buffers` mirrors inline (avoiding per-frame OS thread spawns against injected capture hooks & Windows loader lock), adds swap-chain hook telemetry, and tracks Streamline FG frame rejection counters (`#6111`).
  - **Warm-Manifest Fast-Skip Protection:** Allowlists Hurricane's runtime-only launcher flags in `warm-manifest-v1.bin` so flipping display, HUD, HDR, or capture toggles never forces a pipeline warm re-scan.
- **Zero-Shader-Cache-Invalidation `v72` Community Upgrades:**
  - **Razor-Sharp DLSS & FSR Textures (`LOD_BIAS_SEC` + 16x Anisotropy):** Passes the title's secondary upscaler mip-LOD bias (word 12) cleanly to host D3D12 samplers (`LARP_SECONDARY_BIAS=0` opt-out) so upscaled textures no longer sample 1–2 mip levels blurry, plus automatic `16x` anisotropic filtering on AMD (`LARP_ANISOTROPY=<2..16>`).
  - **Smoother Camera Zoom & ADS Streaming:** 16-shard CLOCK DirectStorage zlib working-set cache (`LARP_INFLATE_CACHE_MB`, RAM-scaled, auto-disabled `<15 GiB`) eliminates repeated decompression stalls when zooming/aiming, paired with `O(1)` descriptor log range slicing (`#4910`) and multithreaded `16 MiB+` texture detiling (`#3635`).
  - **Intel `clzero` Fast-Path (`#4991`):** Queries `QueryWorkingSetEx` before `VirtualQuery` in `writable_end` to cut emulated `clzero` loop overhead on Intel CPUs.
  - **AMD `0x887A0006` Cold-Start RT Crash & FFX Safety Guards:** Drops ray-query dispatches targeting unbuilt TLAS blocks instead of binding an empty TLAS (`SousaTrashBin/larp` `747eec1`), and guards FidelityFX Frame Gen against lost devices & mismatched frame sizes (`vodka-rdna` `1d23ea2e`).
  - **Native First-Person (`F7`) Overhaul (`#2767`):** Uses native `view_state` transitions, unlocks the native 1P/3P prompt, and eliminates redundant 1P transition blinks while preserving cutscenes & wardrobe cameras.
- **Measured PGO-Optimized `x86-64-v3` Release (`187.2B` execution-count profile across `39,357` functions, freshly captured on `v79`):**
  - `1.3 – 3.2 ms` CPU frame prep even at **`10,000 – 13,951 draws/frame`** (`0` dropped frames, `1.6 – 2.7 ms` median frame-to-frame delta).
- **CPU / D3D12 Translation Pipeline:**
  - Latency-aware deferred command-list coalescing (`192w` early close, scoped critical-path `wait_with_help`, 8 P-core defer workers, upload-list merging).
  - Lock-free `HostList::deferred` caches, 256-shard cache-line-aligned `descriptor::stage`, 64-way `GLOBAL_TABLE_LOCKS`, size-bucketed `O(log N)` FreeRuns `pieces` allocator, pooled zeroed 16 MiB heaps (`LARP_ZEROED_COPIES`), AVX2 `vmovntdq` WC upload staging, and parallel `heap_buffers` mirror pass.
- **Gameplay, Input, Mod Compatibility & Audio Polish:**
  - **Full `Kerosene.asi` / `ViceHook.dll` Compatibility:** `bin\larp-hurricane.exe` preserves the `larp*` executable prefix so Kerosene detects `larp` automatically (`F5` Menu, `F4` Ghost, `F9` Hurricane Telemetry — zero hotkey collision).
  - **Live Crowd & Traffic Density Hooks** configurable from the launcher and `settings.ini`.
  - **Object Detail Distance (`LOD Hold`)** to prevent distant foliage/tree pop-in.
  - **Automatic Controller / KB+M Handoff** (GameSir G7 Pro, XInput, DualSense/DS4 phantom-slot mirroring & rumble routing).
  - **Audio Stability:** Background-isolated APU Opus & XMA decoder workers with FTZ/DAZ subnormal flush + one-click launcher **Force Stereo** toggle for USB DAC / Focusrite Scarlett setups.

---

## Quick Start (Portable Release)

1. Download **`Hurricane-v83-portable-x86_64-v3.zip`** from [**Releases**](https://github.com/Kham-Dev/Hurricane/releases) and extract it to a folder (e.g. `C:\Games\Hurricane\`).
2. Double-click **`Hurricane.exe`**.
3. On the **PLAY** tab, select your unpacked game directory (`game_scarlett_master.exe` folder).
4. *(NVIDIA GPUs — first time only)* Click the top-right **`NV HEAP`** pill in `Hurricane.exe` (or run `.\bin\larp-hurricane.exe nv-profile --mb 2048` in Admin PowerShell; use `1024` for 8–10 GB VRAM cards).
5. Hit **`LAUNCH HURRICANE`** — wait for the top pipeline counter to reach `100%`, then enjoy!
   - Press **`F9`** to cycle the Pro telemetry HUD.
   - Press **`F10`** (or **`View + Menu`** on controller) anytime for live in-game settings.

> **Upgrading from an older `larp` or `Khamcity` build?** Open the **UPDATES & SAVES** tab — Hurricane automatically imports existing settings (`khamcity.ini` → `hurricane.ini`) and checks for existing saves without losing progress.

---

## Building from Source

Requirements: **Windows 10/11 x64**, **Rust `stable`**, **Visual Studio 2022 C++ Build Tools**, and **Windows 10/11 SDK** (`dxc.exe` + `rc.exe`).

```powershell
# 1. Run unit tests
cargo test -p hurricane-launcher
cargo test -p larp-gpu --lib frame::
cargo test -p larp-gpu --lib overlay::
cargo test -p larp-hle --lib settings::

# 2. Build the native Hurricane launcher (embeds Flower-in-a-Hurricane icon + VERSIONINFO)
$env:LARP_BUILD = "Hurricane-v80"
$env:RUSTFLAGS  = "-C target-cpu=x86-64-v3"
cargo build --release -p hurricane-launcher

# 3. Build the runtime binary
cargo build --release -p larp
```

Copy `target\release\Hurricane.exe` to your portable folder root and `target\release\larp.exe` into `bin\larp-hurricane.exe` (keeping `bin\D3D12\`, `bin\dlss\`, `bin\fsr\`, `bin\streamline\`, and `bin\shader-replace\` intact).

<details>
<summary><strong>Optional: Two-Stage PGO Build (Profile-Guided Optimization)</strong></summary>

Because the runtime exits via `TerminateProcess`, instrumented builds **must** pass `--features pgo-flush` so LLVM flushes `.profraw` cleanly before exit:

```powershell
# Stage 1: Instrumented capture build (use a path without spaces for profile-generate)
$env:CARGO_TARGET_DIR = "C:\pgo-build\target-pgo-gen"
$env:LARP_BUILD = "Hurricane-v71-pgo-gen"
$env:RUSTFLAGS  = "-C target-cpu=x86-64-v3 -C profile-generate=C:\pgo-build\raw"
cargo +stable build --release -p larp --features pgo-flush

# Stage 2: Run 2-3 min of real driving/combat, close cleanly via X, then merge:
llvm-profdata merge -o pgo.profdata <path-to-larp-game-*.profraw>

# Stage 3: Final PGO-optimized release (WITHOUT pgo-flush, same toolchain as Stage 1)
$env:CARGO_TARGET_DIR = "C:\pgo-build\target-pgo-use"
$env:LARP_BUILD = "Hurricane-v71"
$env:RUSTFLAGS  = "-C target-cpu=x86-64-v3 -C profile-use=$PWD\pgo.profdata -C llvm-args=-pgo-warn-missing-function=false"
cargo +stable build --release -p larp
```

</details>

---

## Documentation & Troubleshooting

All upstream technical guides are preserved under [`docs/`](docs/):
- **[Setup & Quick Start](docs/setup-and-quickstart.md)** — `nv-profile`, Series S vs X VRAM presets, save migration, Streamline & MFG Unlocker
- **[Troubleshooting & Crash Offsets](docs/troubleshooting-and-crashes.md)** — fixes for `0x887A0005`, AMD `amdxc64.dll`, `WaterTarget`, and audio devices
- **[Controls, Input & Mods](docs/controls-and-input.md)** — Raw Input mouse camera, DualSense HID, SDL3 controllers, and `mods\` ASI/DLL loader
- **[Environment Variables Reference](docs/environment-variables.md)** — complete `LARP_*` reference

---

## Credits, Community Thanks & License

This project stands completely on the shoulders of the open-source emulation and reverse-engineering community. **Massive thank you** to everyone whose code, reverse engineering, bug reports, shader work, and hardware testing made this possible:

### Upstream Foundations
- **[LarpCity (`larpcity/larp`)](https://github.com/larpcity/larp)** (`GPL-3.0-or-later`) — the primary upstream repository, pipeline residency design, shader replacement suite, and community hub this fork builds directly on.
- **CNF (`larp` commit `1c2a608`, `GPL-3.0-or-later`)** — the original `larp` runtime that started it all.
- **[VIctory](https://github.com/Marvisak/VIctory)** by **Marvisak** and contributors (`GPL-3.0-or-later`).
- **[Darner](https://github.com/tyr0nsur/Darner)** (`TrustNo1` & contributors, `GPL-3.0-or-later`) — DualSense HID, prompts, `nv-profile`, HDR10, exposure, AMD fixes, phone audio, direct 1:1 mouse camera, and world-map mouse hooks.
- **[XCL](https://github.com/ivall/xcl)** by **ivall** and contributors (`GPL-2.0-only`) as behavioral reference.

### Community Contributors, Fork Authors & Testers
Deep appreciation to everyone across the scene whose PRs, captures, forks, and late-night debugging pushed this layer forward:
- **Core Reviewers, GPU, Shaders, Memory & Stability:** `@vanya890`, `@ZerefDragnee1l`, `@Kal0s-design`, `@weidana678-star`, `@snakeed`, `@erdtreefaithful`, `@yyc160`, `@kadiratesdev`, `@ambrosia-works`, `@Lakanya`, `@smacket-dev`, `@prikhi`, `@SteamEngineAmur`, `@ExzoTikStyle`, `@unluckiestly`, `@mikakod`, `@az1111mb`, `@HolyRoses`, `@DriifterSelf`, `@Logan1h`, `@iws322112`, `@rtho782`, `@kirksw`, `@talfour`, `@Sans0001010`, `@owsware`, `@Bud-Open`, `@SousaTrashBin`, `@s3lverd`, `@startRED`, `@byburak3525`, and **Mitto** (`drawn-pipelines.txt` hot-PSO residency design).
- **AMD RDNA, Community Forks & Linux/SteamOS:** `@Dyll-Dot`, `@Skilletz-ttv`, `@Spo7ty`, `@iceboerg00` (`larp-amd`), `@Bov3rs` (`larp-amd`), `@Zelbrad` (`VIda-LARP`), **`@skuza-oss` (`VODKA`)**, **`@VGLALALA` (`vodka-rdna`)**, **`@fixafail` (`Legend`)**, **`@funkyraptorzz` (`funk-larp`)**, `@hasmangreg`, `@StormicK` (`larp-amd-linux`), `@MrStuffnStuff` (`larp-amd-linux`), `@cadae`, `@r32601366`.
- **Controls, First-Person, Input, Ultrawide, UI & Localisation:** `@Stygia`, `@greedtv92`, `@IndianStalker`, `@Kassadd`, `@860776819`, `@Logard0`, `@Lynat1k`, `@Wraithstalker90`, `@H-Bole`, `@Magn-coder`, `@SheppardX`, `@Omnicrash`, `@compl3xity1337`.
- **Community Moderators & Hardware Testers:** **Xinsys**, **NotPecunia**, and our dedicated AMD & NVIDIA playtesters whose real-world `play.log` captures helped squash audio glitches, VRAM edge cases, and AMD/NVIDIA parity issues.
- **Hurricane Maintainer:** **`-Kham-`**
- **Engineering Partner:** **Google Gemini** — co-building and profiling `v1 → v76` alongside `-Kham-` to keep the layer fast, clean, and rock-solid.

### License
Licensed under **GPL-3.0-or-later**. See [LICENSE](LICENSE).
