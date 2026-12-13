//! Hurricane Studio Obsidian-Plum desktop renderer for `Hurricane.exe`.
//! Double-buffered 32-bit GDI DIB section with exact `GetTextMetricsW`
//! cap-height centering, strict zero-overlap column width budgeting,
//! anti-aliased rounded studio cards/pills, and native scrollable pop-out pickers.

use std::collections::HashMap;
use std::ffi::c_void;

use crate::config::{BUILD_TAG, LauncherConfig};
use crate::hw::{HardwareInfo, HeapStatus, ProfileChoice, compute_tuning};

pub const BASE_W: u32 = 1160;
pub const BASE_H: u32 = 700;

/// Maximum rows visible inside an open pop-out picker viewport at once.
pub const PICKER_VISIBLE_ROWS: usize = 9;

pub type Rgb = (u8, u8, u8);

// Unified Hurricane Studio Obsidian-Plum palette (matched pixel-for-pixel with F10 Settings & F9 HUD).
const BG_TL: Rgb = (0x1B, 0x0C, 0x26);
const BG_BL: Rgb = (0x10, 0x07, 0x17);
const BG_TR: Rgb = (0x2D, 0x14, 0x3C);
const BG_BR: Rgb = (0x1C, 0x0C, 0x28);

const BAR_TOP: Rgb = (0x12, 0x08, 0x1C);
const BAR_BOT: Rgb = (0x1A, 0x0C, 0x26);
const FOOT_BG: Rgb = (0x0D, 0x06, 0x15);

const CARD_TOP: Rgb = (0x15, 0x0B, 0x20);
const CARD_BOT: Rgb = (0x0F, 0x07, 0x18);
const RECESS_BG: Rgb = (0x0B, 0x05, 0x12);
const PILL_BG: Rgb = (0x24, 0x12, 0x35);
const TAB_ACTIVE: Rgb = (0x2F, 0x17, 0x45);
const TAB_HOVER: Rgb = (0x23, 0x11, 0x35);

const PALM_DARK: Rgb = (0x0A, 0x04, 0x10);
const MODAL_BG: Rgb = (0x19, 0x0C, 0x25);
const MODAL_FOOT: Rgb = (0x10, 0x07, 0x19);
const CALLOUT_BG: Rgb = (0x1A, 0x0E, 0x26);

const ROW_SEL_L: Rgb = (0x36, 0x1B, 0x4D);
const ROW_SEL_R: Rgb = (0x22, 0x10, 0x34);
const ROW_HOV: Rgb = (0x24, 0x12, 0x36);
const SWITCH_OFF: Rgb = (0x2F, 0x1B, 0x40);
const SELECT_INK: Rgb = (0x12, 0x05, 0x1B);

const WHITE: Rgb = (0xFF, 0xFF, 0xFF);
const BODY_TEXT: Rgb = (0xEF, 0xE6, 0xF5);
const LILAC: Rgb = (0xC6, 0xAC, 0xD4);
const DIM: Rgb = (0x8D, 0x77, 0x9C);
const PINK: Rgb = (0xFD, 0x74, 0xAF);
const PINK_HOVER: Rgb = (0xFF, 0x96, 0xC6);
const PINK_LIGHT: Rgb = (0xFF, 0xBC, 0xDC);
const PINK_DEEP: Rgb = (0xE0, 0x4C, 0x8E);
const MINT: Rgb = (0x8A, 0xEC, 0xB8);
const MINT_BG: Rgb = (0x14, 0x30, 0x26);
const AMBER: Rgb = (0xFF, 0xC8, 0x6B);
const AMBER_BG: Rgb = (0x35, 0x22, 0x13);
const WARN_RED: Rgb = (0xFF, 0x7A, 0x8A);
const WARN_BG: Rgb = (0x38, 0x15, 0x2C);
const NEUTRAL_BG: Rgb = (0x28, 0x19, 0x3C);

const HEAD_FACE: &str = "Bahnschrift SemiBold Condensed";
const BODY_FACE: &str = "Segoe UI";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Play = 0,
    Setup = 1,
    Graphics = 2,
    Engine = 3,
    Builds = 4,
    Mods = 5,
    Credits = 6,
}

impl Tab {
    pub const ALL: [Tab; 7] = [Tab::Play, Tab::Setup, Tab::Graphics, Tab::Engine, Tab::Builds, Tab::Mods, Tab::Credits];
    pub fn label(self) -> &'static str {
        match self {
            Tab::Play => "PLAY",
            Tab::Setup => "PC SETUP",
            Tab::Graphics => "GRAPHICS",
            Tab::Engine => "ENGINE",
            Tab::Builds => "UPDATES & SAVES",
            Tab::Mods => "MODS",
            Tab::Credits => "CREDITS",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    SelectTab(Tab),
    RowClick(usize, i32), // (row_index, delta: -1 left, +1 right/toggle)
    OpenPicker(RowId, usize),
    ClosePicker,
    PickerPick(usize),
    PickerScroll(i32),
    PickerConfirm,
    BrowseGameDir,
    SnatchSavesAuto,
    ImportSavesFolder,
    ImportBuildFile,
    SwitchArchivedBuild,
    BackupSavesNow,
    RestoreSaveBackup,
    ExportSavesZip,
    ClearShaderCache,
    ResetConsoleDefaults,
    Launch,
    OpenLogs,
    OpenMods,
    OpenRoot,
    ViewPlayLog,
    FixNvidiaHeap,
    RescanPcSetup,
    OpenHagsSettings,
    OpenPagefileSettings,
    RefreshMods,
    CheckUpdates,
    InstallUpdate,
    OpenUpdateTab,
    CloseUpdatePopup,
    UpdatePopupScroll(i32),
    OpenReleasePage,
    OpenHurricaneGitHub,
    OpenUpstreamGitHub,
}

#[derive(Clone, Copy, Debug)]
pub struct HitRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub action: Action,
    pub row_idx: Option<usize>,
}

impl HitRect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

#[derive(Clone, Debug)]
pub enum RowKind {
    Toggle(bool),
    Picker { value: String, count: usize },
    Path { value: String, valid: bool },
    ActionButton { value: String, button: String, action: Action, ok: bool },
    HealthCheck { status: crate::setup::CheckLevel, badge: String, value: String, action: Option<(String, Action)> },
    ModToggle { enabled: bool },
    Info(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowId {
    GameDir,
    Console,
    HardwareProfile,
    SkipIntro,
    AdvancedInfo,
    PerfOverlay,
    CaptureMode,
    KeyboardDriving,
    SmoothSteering,
    FlightMouse,
    SnatchSavesAuto,
    ImportSavesFolder,
    Resolution,
    DisplayMode,
    FrameRate,
    Upscaler,
    UpscalerMode,
    FrameGeneration,
    FgBackend,
    MfgUnlocker,
    RayReconstruction,
    DepthOfField,
    Hdr,
    PedDensity,
    VehicleDensity,
    ResetConsoleDefaults,
    ReflexSleep,
    AntiLag2,
    PreloadThreads,
    FeedDirect,
    ShaderSuite,
    AsyncCompute,
    KeptMips,
    StreamBudget,
    AudioBuffer,
    AudioForceStereo,
    DiagnosticsMode,
    PgoGenMode,
    GitHubUpdate,
    ImportBuild,
    SelectArchivedBuild,
    ApplyArchivedBuild,
    BackupSaves,
    SelectSaveBackup,
    RestoreBackup,
    ExportSaves,
    ClearCache,
    ModItem(usize),
    EmptyMods,
    CreditHurricane,
    CreditFoundations,
    CreditCoreGpu,
    CreditAmdLinux,
    CreditInputUi,
    CreditTesters,
    CreditRepoLink,
    CreditUpstreamLink,
    SetupDriver,
    SetupPagefile,
    SetupVendorRuntime,
    SetupHags,
    SetupGameFiles,
    SetupShaders,
    SetupRemappers,
    SetupMemoryDisk,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImpactLevel {
    Cool,
    Neutral,
    Warm,
    Hot,
}

#[derive(Clone, Debug)]
pub struct UiRow {
    pub id: RowId,
    pub label: String,
    pub desc_title: String,
    pub desc_body: String,
    pub impact: Option<(String, ImpactLevel)>,
    pub kind: RowKind,
}

#[derive(Clone, Debug)]
pub struct PickerOption {
    pub label: String,
    pub sub: Option<String>,
    pub badge: Option<String>,
    pub badge_mint: bool,
    pub is_current: bool,
}

#[derive(Clone, Debug)]
pub struct PickerMeta {
    pub title: String,
    pub subtitle: String,
    pub confirm_label: Option<&'static str>,
    pub options: Vec<PickerOption>,
    pub current: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct PickerState {
    pub row_id: RowId,
    pub scroll: usize,
    pub focused: usize,
}

impl PickerState {
    pub fn new(row_id: RowId, current: usize, total: usize) -> Self {
        let focused = current.min(total.saturating_sub(1));
        let mut s = Self { row_id, scroll: 0, focused };
        s.ensure_visible(total);
        s
    }

    pub fn ensure_visible(&mut self, total: usize) {
        if total == 0 {
            self.focused = 0;
            self.scroll = 0;
            return;
        }
        self.focused = self.focused.min(total - 1);
        let max_scroll = total.saturating_sub(PICKER_VISIBLE_ROWS);
        if self.focused < self.scroll {
            self.scroll = self.focused;
        } else if self.focused >= self.scroll + PICKER_VISIBLE_ROWS {
            self.scroll = self.focused + 1 - PICKER_VISIBLE_ROWS;
        }
        self.scroll = self.scroll.min(max_scroll);
    }

    pub fn scroll_by(&mut self, delta: i32, total: usize) {
        let max_scroll = total.saturating_sub(PICKER_VISIBLE_ROWS);
        let next = (self.scroll as isize + delta as isize).clamp(0, max_scroll as isize) as usize;
        self.scroll = next;
    }

    pub fn move_focus(&mut self, delta: i32, total: usize) {
        if total == 0 {
            return;
        }
        let next = (self.focused as isize + delta as isize).clamp(0, (total - 1) as isize) as usize;
        self.focused = next;
        self.ensure_visible(total);
    }
}

pub struct UiState {
    pub tab: Tab,
    pub selected: usize,
    pub hover_action: Option<Action>,
    pub hover_row: Option<usize>,
    pub picker: Option<PickerState>,
    pub update_popup_open: bool,
    pub update_popup_scroll: usize,
    pub heap_status: HeapStatus,
    pub setup_report: crate::setup::PcSetupReport,
    pub update_state: crate::updater::UpdateState,
    pub running_pid: Option<u32>,
    pub status_text: String,
    pub status_is_error: bool,
    #[cfg(test)]
    pub preview_launch_ready: bool,
}

impl UiState {
    pub fn new(cfg: &LauncherConfig, hw: &HardwareInfo) -> Self {
        let (status_text, status_is_error) = if !cfg.larp_exe_valid() {
            ("Engine binary not found — keep Hurricane.exe beside the bin\\ folder".to_owned(), true)
        } else if !cfg.game_dir_valid() {
            ("Select your game folder (game_scarlett_master.exe) to play".to_owned(), true)
        } else if hw.vendor == crate::hw::GpuVendor::Nvidia {
            (format!("Ready — {BUILD_TAG} (-Kham-) · NVIDIA DLSS + Cool Thermal Defaults active"), false)
        } else if hw.vendor == crate::hw::GpuVendor::Amd {
            (format!("Ready — {BUILD_TAG} (-Kham-) · AMD FSR 4 / 3.1 + Anti-Lag 2 active"), false)
        } else {
            (format!("Ready — {BUILD_TAG} (-Kham-) · Universal Safe & Cool Defaults active"), false)
        };
        let heap_status = if hw.vendor == crate::hw::GpuVendor::Nvidia {
            HeapStatus::Checking
        } else {
            HeapStatus::NotNvidia
        };
        #[cfg(test)]
        let setup_report = crate::setup::PcSetupReport::mock_clean();
        #[cfg(not(test))]
        let setup_report = crate::setup::PcSetupReport::scan(cfg, hw);
        Self {
            tab: Tab::Play,
            selected: 0,
            hover_action: None,
            hover_row: None,
            picker: None,
            update_popup_open: false,
            update_popup_scroll: 0,
            heap_status,
            setup_report,
            update_state: crate::updater::UpdateState::Idle,
            running_pid: None,
            status_text,
            status_is_error,
            #[cfg(test)]
            preview_launch_ready: false,
        }
    }
}

pub fn rows_for_tab(tab: Tab, cfg: &LauncherConfig, hw: &HardwareInfo) -> Vec<UiRow> {
    let dummy_setup = crate::setup::PcSetupReport {
        driver_version: None,
        pagefile_system_managed: true,
        hags_enabled: Some(true),
        shader_dxil_count: 0,
        shader_heap_count: 0,
        shader_has_decal_interface: false,
        shader_defines_nonempty: false,
        shader_foreign_dirs: Vec::new(),
        remappers: Vec::new(),
        steam_running: false,
        disk_free_gb: 0,
        runtime_missing: Vec::new(),
        amd_antilag2_dll: false,
    };
    rows_for_tab_full(tab, cfg, hw, &crate::updater::UpdateState::Idle, HeapStatus::Checking, &dummy_setup)
}

pub fn rows_for_tab_full(
    tab: Tab,
    cfg: &LauncherConfig,
    hw: &HardwareInfo,
    update_state: &crate::updater::UpdateState,
    heap_status: HeapStatus,
    setup: &crate::setup::PcSetupReport,
) -> Vec<UiRow> {
    let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;
    let is_amd = hw.vendor == crate::hw::GpuVendor::Amd;
    let adv = cfg.advanced_info;
    match tab {
        Tab::Setup => build_setup_rows(cfg, hw, heap_status, setup),
        Tab::Play => vec![
            UiRow {
                id: RowId::GameDir,
                label: "Game Directory".into(),
                desc_title: "GAME DIRECTORY".into(),
                desc_body: if adv {
                    "Folder containing game_scarlett_master.exe. Saved to game-dir.txt and validated before launch.".into()
                } else {
                    "Pick the folder where your game files are installed (the folder with game_scarlett_master.exe).".into()
                },
                impact: None,
                kind: RowKind::Path {
                    value: if cfg.game_dir.trim().is_empty() {
                        "Not configured".into()
                    } else {
                        crate::config::redact_user_path(&cfg.game_dir)
                    },
                    valid: cfg.game_dir_valid(),
                },
            },
            UiRow {
                id: RowId::Console,
                label: "Graphics Quality Preset".into(),
                desc_title: "GRAPHICS QUALITY PRESET".into(),
                desc_body: if adv {
                    "Xbox Series X runs full native quality assets (6236 MB stream pool, higher RTGI/shadow resolution & GPU load). Xbox Series S cuts VRAM & shader load for 8 GB cards and lower temperatures.".into()
                } else {
                    "Xbox Series X delivers full lighting, shadows, and textures for best visuals. Xbox Series S uses lighter visuals for smoother FPS, lower temperatures, and 8 GB graphics cards.".into()
                },
                impact: Some(if cfg.console == "series-s" {
                    ("GPU LOAD: LIGHTER · VRAM: LOW · TEMPS: COOLER".into(), ImpactLevel::Cool)
                } else {
                    ("GPU LOAD: HIGH · VRAM: HIGH · TEMPS: WARMER".into(), ImpactLevel::Warm)
                }),
                kind: RowKind::Picker {
                    value: if cfg.console == "series-s" { "Xbox Series S".into() } else { "Xbox Series X".into() },
                    count: 2,
                },
            },
            UiRow {
                id: RowId::HardwareProfile,
                label: "PC Performance Tier".into(),
                desc_title: "AUTO PC PERFORMANCE TIER".into(),
                desc_body: if adv {
                    "Automatically sizes kept-mip VRAM cache, deferred command-list workers, and DirectStorage staging buffers for your detected GPU VRAM and CPU threads.".into()
                } else {
                    "Automatically tunes memory and CPU settings to match your graphics card and processor so the game runs smoothly without manual tweaking.".into()
                },
                impact: Some(("AUTO-TUNED FOR YOUR PC HARDWARE".into(), ImpactLevel::Cool)),
                kind: RowKind::Picker { value: cfg.profile.label(hw), count: ProfileChoice::ALL.len() },
            },
            UiRow {
                id: RowId::SkipIntro,
                label: "Skip Intro Video".into(),
                desc_title: "SKIP INTRO VIDEO".into(),
                desc_body: if adv {
                    "Passes -skipToIIS so the title boots straight to the loading/account screen without playing the intro movie.".into()
                } else {
                    "Jumps straight into loading without playing the startup intro video every time you launch.".into()
                },
                impact: Some(("NO PERFORMANCE OR TEMP IMPACT".into(), ImpactLevel::Neutral)),
                kind: RowKind::Toggle(cfg.skip_intro),
            },
            UiRow {
                id: RowId::AdvancedInfo,
                label: "Advanced Technical Info".into(),
                desc_title: "PLAIN PLAYER MODE VS TECHNICAL DETAILS".into(),
                desc_body: if adv {
                    "ON — showing full engine flag names, worker thread counts, VRAM cache sizing, and low-level D3D12/driver notes across all menus.".into()
                } else {
                    "OFF (Recommended) — keeps all setting descriptions in plain, easy-to-read player language. Turn ON if you want developer & technical details.".into()
                },
                impact: Some((
                    if adv { "UI MODE: TECHNICAL / ENTHUSIAST DETAILS".into() } else { "UI MODE: CLEAN PLAYER DESCRIPTIONS".into() },
                    ImpactLevel::Neutral,
                )),
                kind: RowKind::Toggle(cfg.advanced_info),
            },
            UiRow {
                id: RowId::PerfOverlay,
                label: "FPS & Stats Counter (F9)".into(),
                desc_title: "IN-GAME FPS & PERFORMANCE HUD (F9)".into(),
                desc_body: if adv {
                    "Choose whether F9 starts Off, compact Mini HUD, or the top-right Telemetry Card painted on a 2 Hz background thread (0.00 ms present overhead).".into()
                } else {
                    "Shows live FPS, smoothness graph, and hardware usage in the corner of your screen. Press F9 anytime in-game to toggle or hide it with zero FPS loss.".into()
                },
                impact: Some(("0% FPS COST · NO EXTRA HEAT".into(), ImpactLevel::Cool)),
                kind: RowKind::Picker {
                    value: match cfg.perf_overlay.as_str() {
                        "mini" => "Mini HUD".into(),
                        "1" => "Telemetry Card".into(),
                        _ => "Off".into(),
                    },
                    count: 3,
                },
            },
            UiRow {
                id: RowId::CaptureMode,
                label: "Streaming / Recording Mode".into(),
                desc_title: "DISCORD & OBS CAPTURE OPTIMIZATION".into(),
                desc_body: if adv {
                    if is_nvidia {
                        "Sets LARP_CAPTURE_MODE=1: forces Reflex Sleep ON (NVENC/DWM headroom), normalizes worker priorities (LARP_WORKER_PRIORITY=normal, LARP_OPT_RECORD_PRIORITY=0) so discord_clips/OBS never starve, and uses DWM Composed Flip (LARP_BORDERLESS_COMPOSED=1, LARP_NO_TEARING=1).".into()
                    } else {
                        "Sets LARP_CAPTURE_MODE=1: normalizes worker priorities (LARP_WORKER_PRIORITY=normal, LARP_OPT_RECORD_PRIORITY=0) so discord_clips/OBS/AMF encoders never starve, and uses DWM Composed Flip (LARP_BORDERLESS_COMPOSED=1, LARP_NO_TEARING=1).".into()
                    }
                } else if is_nvidia {
                    "Prevents Discord screen share, Discord Clips, and OBS Studio from tanking your FPS. Balances GPU pacing, CPU priority, and borderless flip mode so recording stays smooth. Tip: turn off Discord's Legacy Game Overlay when using DLSS Frame Gen.".into()
                } else {
                    "Prevents Discord screen share, Discord Clips, and OBS Studio from tanking your FPS. Balances GPU pacing, CPU priority, and borderless flip mode so recording stays smooth. Tip: turn off Discord's Legacy Game Overlay when using FSR Frame Gen.".into()
                },
                impact: Some(if cfg.capture_mode {
                    ("SMOOTH CAPTURE · PROTECTS DISCORD / OBS / CLIPS FPS".into(), ImpactLevel::Cool)
                } else {
                    ("MAX RAW FPS · TURN ON WHEN STREAMING OR RECORDING".into(), ImpactLevel::Neutral)
                }),
                kind: RowKind::Toggle(cfg.capture_mode),
            },
            UiRow {
                id: RowId::KeyboardDriving,
                label: "PC Keyboard Driving (W/S Gas)".into(),
                desc_title: "KEYBOARD DRIVING & BOAT JUMP (LIVE IN F10)".into(),
                desc_body: if adv {
                    "Sets keyboard_driving=1 in controls.ini: W/S act as RT/LT gas/brake in cars, bikes, and boats, A/D steer, Shift/Ctrl lean, Space is handbrake on land (and keeps Jump on boats). Toggleable live in F10 -> Controls.".into()
                } else {
                    "Lets you drive cars, bikes, and boats with W/S gas & brake, A/D steer, and Space handbrake (boats keep Space to jump). Leave ON for standard PC controls — also live in F10 -> Controls.".into()
                },
                impact: Some(("CLASSIC PC DRIVING · ALSO LIVE IN F10".into(), ImpactLevel::Cool)),
                kind: RowKind::Toggle(cfg.keyboard_driving),
            },
            UiRow {
                id: RowId::SmoothSteering,
                label: "Smooth Keyboard Steering".into(),
                desc_title: "PROGRESSIVE A/D CAR & BIKE STEERING (LIVE IN F10)".into(),
                desc_body: if adv {
                    "Sets smooth_steering=1 in controls.ini (120 ms exponential attack ramp, 0.55x self-centering, dead-zone lift). Stops A/D taps from snapping straight to 100% full steering lock at highway speed.".into()
                } else {
                    "Smooths out A/D keyboard steering in cars and bikes so short taps make gentle lane changes instead of snapping straight to full lock at high speed. Toggleable live in F10 -> Controls.".into()
                },
                impact: Some((
                    if cfg.smooth_steering {
                        "SMOOTH PROGRESSIVE A/D STEERING · RECOMMENDED FOR KB+M".into()
                    } else {
                        "INSTANT DIGITAL STEERING · TURN ON FOR SMOOTHER HIGHWAY DRIVING".into()
                    },
                    ImpactLevel::Cool,
                )),
                kind: RowKind::Toggle(cfg.smooth_steering),
            },
            UiRow {
                id: RowId::FlightMouse,
                label: "Mouse Flight (Planes & Helis)".into(),
                desc_title: "AIRCRAFT FLIGHT CONTROLS & MOUSE PITCH/ROLL (LIVE IN F10)".into(),
                desc_body: if adv {
                    "Sets flight_mouse=1 in controls.ini so the mouse steers left-stick pitch/roll in Seat::AircraftPilot. Classic PC keys: W/S throttle, A/D yaw, Num8/5 or I/K pitch, Num4/6 or J/L roll, Space fire, G gear. Rebind any key live in F10 -> KEYS -> Aircraft.".into()
                } else {
                    "Turn ON to steer planes & helicopters with your mouse (pitch & roll). Keyboard flight keys (always active): W/S throttle, A/D rudder, Num8/5 or I/K pitch up/down, Num4/6 or J/L roll, Space fire, G landing gear. Open F10 -> KEYS -> Aircraft in-game to view or rebind every key live!".into()
                },
                impact: Some((
                    if cfg.flight_mouse {
                        "MOUSE PITCH/ROLL ON · KEYS: W/S, A/D, I/J/K/L OR NUMPAD".into()
                    } else {
                        "KEYBOARD FLIGHT: W/S THROTTLE · I/K OR NUM8/5 PITCH · J/L OR NUM4/6 ROLL".into()
                    },
                    ImpactLevel::Cool,
                )),
                kind: RowKind::Toggle(cfg.flight_mouse),
            },
            UiRow {
                id: RowId::SnatchSavesAuto,
                label: "Auto-Import Existing Saves".into(),
                desc_title: "AUTOMATIC SAVE IMPORTER".into(),
                desc_body: if adv {
                    "Scans sibling build folders (Hurricane, Khamcity, Darner, Vodka) and AppData for your newest saves and imports them cleanly into Hurricane (backs up existing saves first).".into()
                } else {
                    "Finds your saved games from older builds on this PC and copies them in safely. Never overwrites existing progress without making a backup first.".into()
                },
                impact: None,
                kind: RowKind::ActionButton {
                    value: if cfg.save_file_count > 0 {
                        format!("{} saves loaded", cfg.save_file_count)
                    } else {
                        "No saves yet".into()
                    },
                    button: "SNATCH".into(),
                    action: Action::SnatchSavesAuto,
                    ok: cfg.save_file_count > 0,
                },
            },
            UiRow {
                id: RowId::ImportSavesFolder,
                label: "Import Saves from Folder".into(),
                desc_title: "IMPORT SAVES FROM ANY FOLDER".into(),
                desc_body: if adv {
                    "Pick any other build folder, its data\\7952987A folder, or a saves\\ folder directly. Existing saves are backed up automatically before copying.".into()
                } else {
                    "Manually pick a folder containing your old game saves to copy them in safely. Your current saves are backed up automatically first.".into()
                },
                impact: None,
                kind: RowKind::ActionButton {
                    value: "Pick build or saves folder".into(),
                    button: "BROWSE".into(),
                    action: Action::ImportSavesFolder,
                    ok: cfg.save_file_count > 0,
                },
            },
        ],
        Tab::Graphics => {
            let exceeds = cfg.resolution_exceeds_monitor(hw);
            let (eff_w, _) = cfg.effective_resolution_for(hw);
            let res_impact = if exceeds {
                (
                    format!("TEMP WARNING: EXCEEDS {}×{} SCREEN — HIGHER GPU HEAT & LOWER FPS", hw.monitor_w, hw.monitor_h),
                    ImpactLevel::Hot,
                )
            } else if eff_w >= 3840 {
                ("GPU: VERY HIGH · VRAM: HIGH · TEMPS: HOTTER (4K)".into(), ImpactLevel::Hot)
            } else if eff_w >= 2560 {
                ("GPU: HIGH · VRAM: MEDIUM · TEMPS: NORMAL (1440P)".into(), ImpactLevel::Warm)
            } else {
                ("GPU: BALANCED · VRAM: LOW · TEMPS: COOLER (1080P)".into(), ImpactLevel::Cool)
            };
            let res_count = crate::config::resolution_choices(hw).len();
            let fps_impact = match cfg.frame_rate.as_str() {
                "30" => ("GPU & CPU: LOW · TEMPS: COOLEST & QUIETEST".into(), ImpactLevel::Cool),
                "40" => ("GPU & CPU: MEDIUM · TEMPS: COOLER (GREAT FOR LAPTOPS)".into(), ImpactLevel::Cool),
                _ => ("GPU & CPU: HIGH · TEMPS: WARMER (PUSHES FOR 60 FPS)".into(), ImpactLevel::Warm),
            };
            let upscaler_mode_impact = match cfg.upscaler_mode.as_str() {
                "native" => ("TEMP WARNING: 100% NATIVE RENDER — MAX GPU HEAT & VRAM".into(), ImpactLevel::Hot),
                "ultra quality" => ("GPU: HIGH (77% SCALE) · SHARPEST UPSCALED IMAGE, WARMER".into(), ImpactLevel::Warm),
                "quality" => ("GPU: BALANCED (67% SCALE) · COOLER TEMPS & CRISP SHADOWS".into(), ImpactLevel::Cool),
                "balanced" => ("GPU: LIGHTER (58% SCALE) · HIGHER FPS (SOFTER SHADOWS AT 1080P)".into(), ImpactLevel::Cool),
                _ => ("GPU: LIGHTEST (33–50% SCALE) · COOLEST TEMPS & MAX FPS".into(), ImpactLevel::Cool),
            };
            let fg_impact = match cfg.frame_generation.as_str() {
                "off" => ("NO EXTRA FG OVERHEAD · LOWEST INPUT LAG".into(), ImpactLevel::Neutral),
                "2x" => ("SLIGHT GPU/VRAM LOAD · DOUBLES VISUAL SMOOTHNESS".into(), ImpactLevel::Cool),
                _ => ("HIGHER GPU POWER & TEMPS · MORE INPUT LAG (3X–4X)".into(), ImpactLevel::Warm),
            };
            let ped_pct: u32 = cfg.ped_density.trim_end_matches('%').parse().unwrap_or(100);
            let ped_impact = if ped_pct > 100 {
                ("TEMP WARNING: >100% CROWDS INCREASE CPU HEAT & LOWER FPS".into(), ImpactLevel::Hot)
            } else if ped_pct < 100 {
                ("CPU & GPU: LIGHTER · COOLER TEMPS & HIGHER FPS".into(), ImpactLevel::Cool)
            } else {
                ("STOCK CONSOLE CROWD DENSITY · NORMAL CPU LOAD".into(), ImpactLevel::Neutral)
            };
            let veh_pct: u32 = cfg.vehicle_density.trim_end_matches('%').parse().unwrap_or(100);
            let veh_impact = if veh_pct > 100 {
                ("TEMP WARNING: >100% TRAFFIC INCREASES CPU/GPU HEAT & VRAM".into(), ImpactLevel::Hot)
            } else if veh_pct < 100 {
                ("CPU & GPU: LIGHTER · COOLER TEMPS IN DRIVING & FIGHTS".into(), ImpactLevel::Cool)
            } else {
                ("STOCK CONSOLE TRAFFIC · NORMAL CPU/GPU LOAD".into(), ImpactLevel::Neutral)
            };
            let mut rows = vec![
                UiRow {
                    id: RowId::Resolution,
                    label: "Output Resolution".into(),
                    desc_title: "SCREEN RESOLUTION".into(),
                    desc_body: if exceeds {
                        format!(
                            "Higher than your {}×{} monitor! Rendering extra pixels your screen cannot show raises GPU temperatures, wastes VRAM, and lowers FPS. Pick {}×{} (Native) instead.",
                            hw.monitor_w, hw.monitor_h, hw.monitor_w, hw.monitor_h
                        )
                    } else if adv {
                        format!(
                            "Output back-buffer resolution written to settings.ini (synced with F10). Native {}×{} avoids downscale waste and keeps MPO Direct Flip active.",
                            hw.monitor_w, hw.monitor_h
                        )
                    } else {
                        format!(
                            "Sharpness of the game image. Matching your monitor ({}×{}) gives crisp visuals and smooth FPS. Higher resolutions (like 4K) raise GPU heat and memory use.",
                            hw.monitor_w, hw.monitor_h
                        )
                    },
                    impact: Some(res_impact),
                    kind: RowKind::Picker { value: cfg.resolution_display_label(hw), count: res_count },
                },
                UiRow {
                    id: RowId::DisplayMode,
                    label: "Display Mode".into(),
                    desc_title: "DISPLAY MODE".into(),
                    desc_body: if adv {
                        "Borderless uses Windows 11 Independent Flip / MPO Direct Flip on native-resolution displays for lowest latency and full G-SYNC / FreeSync VRR support.".into()
                    } else {
                        "Borderless fills your screen cleanly with instant Alt-Tab and full G-SYNC / FreeSync smoothness. Windowed runs in a movable desktop window. (Minimizing auto-saves power.)".into()
                    },
                    impact: Some(("MINIMIZING AUTO-THROTTLES TO ~20 FPS TO SAVE HEAT".into(), ImpactLevel::Cool)),
                    kind: RowKind::Picker {
                        value: if cfg.display_mode == "windowed" { "Windowed".into() } else { "Borderless".into() },
                        count: 2,
                    },
                },
                UiRow {
                    id: RowId::FrameRate,
                    label: "Frame-Rate Cap".into(),
                    desc_title: "MAXIMUM FPS LIMIT".into(),
                    desc_body: if adv {
                        "Sets the title's internal tick & frame-rate limit in options.ini. 60 FPS pushes GPU/CPU near full wattage; 40 or 30 FPS lets the GPU idle between frames for much lower temps.".into()
                    } else {
                        "Limits how fast the game renders. 60 FPS feels smoothest, but makes your PC work harder and run warmer. Lowering to 40 or 30 FPS noticeably reduces fan noise and heat.".into()
                    },
                    impact: Some(fps_impact),
                    kind: RowKind::Picker { value: format!("{} FPS", cfg.frame_rate), count: 3 },
                },
                UiRow {
                    id: RowId::Upscaler,
                    label: "Upscaler".into(),
                    desc_title: if is_nvidia {
                        "IMAGE UPSCALING (NVIDIA DLSS / FSR)".into()
                    } else {
                        "IMAGE UPSCALING (AMD FSR 4 / 3.1)".into()
                    },
                    desc_body: if adv {
                        if is_nvidia {
                            "Hardware temporal upscaling in place of the console scaler. NVIDIA DLSS 310.9 runs on RTX Tensor cores for highest quality, higher FPS, and lower GPU shader watts.".into()
                        } else {
                            "AMD FidelityFX SDK upscaling: RDNA 4 GPUs (RX 9060/9070) run FSR 4.1.2 (+ FSR 4.0.2 FG); RDNA 2/3 & Intel run FSR 3.1.6. Reduces shader load and GPU heat.".into()
                        }
                    } else if is_nvidia {
                        "Uses your RTX card's AI cores (DLSS) to boost frame rate and keep graphics card temperatures lower while keeping the picture razor-sharp.".into()
                    } else {
                        "Uses AMD FSR to boost frame rate and keep your graphics card running cooler while maintaining crisp detail (automatically uses FSR 4 on newest Radeon cards).".into()
                    },
                    impact: Some(if cfg.upscaler == "off" {
                        ("CONSOLE SCALER · SLIGHTLY HIGHER GPU HEAT & LOWER CLARITY".into(), ImpactLevel::Warm)
                    } else {
                        ("BOOSTS FPS & LOWERS GPU HEAT VS NATIVE RENDERING".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Picker {
                        value: match cfg.upscaler.as_str() {
                            "dlss" if is_nvidia => "NVIDIA DLSS".into(),
                            "fsr" | "dlss" => "AMD FSR (4 / 3.1)".into(),
                            _ => "Off (Title Scaler)".into(),
                        },
                        count: if is_nvidia { 3 } else { 2 },
                    },
                },
                UiRow {
                    id: RowId::UpscalerMode,
                    label: "Upscaler Quality".into(),
                    desc_title: "UPSCALING SHARPNESS VS HEAT".into(),
                    desc_body: if adv {
                        if is_nvidia {
                            "Internal render scale before upscaling: Performance (50%), Balanced (58%), Quality (67%), Ultra Quality (77%), Native AA (100% DLAA/FSR Native — max GPU shader & RTGI wattage).".into()
                        } else {
                            "Internal render scale before upscaling: Performance (50%), Balanced (58%), Quality (67%), Ultra Quality (77%), Native AA (100% FSR Native AA — max GPU shader & RTGI wattage).".into()
                        }
                    } else {
                        "Controls how hard your graphics card works. Quality looks nearly identical to native while lowering GPU heat and boosting FPS. Native AA gives max sharpness but runs your GPU hottest.".into()
                    },
                    impact: Some(upscaler_mode_impact),
                    kind: RowKind::Picker { value: title_case(&cfg.upscaler_mode), count: 6 },
                },
                UiRow {
                    id: RowId::FrameGeneration,
                    label: "Frame Generation".into(),
                    desc_title: if is_nvidia {
                        "DLSS FRAME GENERATION".into()
                    } else {
                        "AMD FSR FRAME GENERATION".into()
                    },
                    desc_body: if adv {
                        if is_nvidia {
                            "Generates intermediate frames via Streamline DLSS-G (2x doubles 45 base FPS to 90 displayed; 3x/4x needs RTX 40/50 + MFG Unlocker). Uses extra VRAM & optical-flow compute.".into()
                        } else {
                            "Generates 1 extra frame per rendered frame (2x via AMD FSR 4.0.2 / 3.1.6 FG). Mild GPU compute & VRAM overhead for much smoother motion.".into()
                        }
                    } else if is_nvidia {
                        "Creates smooth extra frames between real ones so 45 FPS feels like 90 FPS. 2X is the sweet spot; 3X–4X uses slightly more GPU power and adds a bit more control delay.".into()
                    } else {
                        "Creates an extra smooth frame between real ones so gameplay feels twice as fluid. Uses a small amount of extra graphics memory and power.".into()
                    },
                    impact: Some(fg_impact),
                    kind: RowKind::Picker {
                        value: if cfg.frame_generation == "off" {
                            "Off".into()
                        } else if is_nvidia {
                            cfg.frame_generation.to_ascii_uppercase()
                        } else {
                            "2X (FSR FG)".into()
                        },
                        count: if is_nvidia { 4 } else { 2 },
                    },
                },
            ];
            if is_nvidia {
                rows.push(UiRow {
                    id: RowId::FgBackend,
                    label: "Frame Gen Engine".into(),
                    desc_title: "FRAME GENERATION ENGINE (NVIDIA)".into(),
                    desc_body: if adv {
                        "Streamline 2.14.16 uses NVIDIA's native DLSS-G swapchain pacer (much smoother p95/p99 frame pacing than legacy NGX).".into()
                    } else {
                        "Streamline is NVIDIA's newest, smoothest Frame Generation mode (recommended). Only switch to Legacy if you run into a driver quirk.".into()
                    },
                    impact: Some(("NO EXTRA HEAT · STREAMLINE IS SMOOTHEST".into(), ImpactLevel::Cool)),
                    kind: RowKind::Picker {
                        value: if cfg.fg_backend == "ngx" { "Legacy NGX".into() } else { "Streamline".into() },
                        count: 2,
                    },
                });
                rows.push(UiRow {
                    id: RowId::MfgUnlocker,
                    label: "Multi-Frame Gen (3X–6X)".into(),
                    desc_title: "MULTI-FRAME GENERATION UNLOCKER".into(),
                    desc_body: if adv {
                        "Sets LARP_MFG_UNLOCKER=1 to expose native 3x–6x Multi-Frame Generation on supported RTX 40/50 GPUs without external winmm.dll proxies.".into()
                    } else {
                        "Unlocks 3X–6X Frame Generation modes on compatible RTX 40 and 50 series graphics cards. Leave Off if you only use standard 2X.".into()
                    },
                    impact: Some(("RTX 40/50 ONLY · 3X+ USES SLIGHTLY MORE GPU POWER".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Toggle(cfg.mfg_unlocker),
                });
                rows.push(UiRow {
                    id: RowId::RayReconstruction,
                    label: "DLSS Ray Reconstruction (Experimental)".into(),
                    desc_title: "EXPERIMENTAL: DLSS RAY RECONSTRUCTION (RT DENOISER)".into(),
                    desc_body: if adv {
                        if cfg.has_dlssd {
                            "Replaces standard RT reflection & shadow denoising with NVIDIA NGX SuperSamplingDenoising (LARP_RR=1, bin\\dlss\\nvngx_dlssd.dll detected). Dramatically reduces RT reflection shimmer; keeps DLSS SR hot for cutscenes.".into()
                        } else {
                            "Experimental NVIDIA DLSS Ray Reconstruction (LARP_RR=1). Place nvngx_dlssd.dll inside bin\\dlss\\ to activate; gracefully falls back to standard DLSS SR when missing.".into()
                        }
                    } else if cfg.has_dlssd {
                        "Experimental RTX AI denoiser that smooths out shimmering ray-traced reflections and shadows (nvngx_dlssd.dll ready). Uses a little extra GPU power and VRAM — turn Off if you prefer stock console look.".into()
                    } else {
                        "Experimental RTX AI denoiser for cleaner ray-traced reflections. Needs nvngx_dlssd.dll in bin\\dlss\\ (falls back safely to normal DLSS if missing).".into()
                    },
                    impact: Some(if !cfg.has_dlssd {
                        ("EXPERIMENTAL · REQUIRES bin\\dlss\\nvngx_dlssd.dll".into(), ImpactLevel::Warm)
                    } else if cfg.ray_reconstruction {
                        ("EXPERIMENTAL · SMOOTHER RT REFLECTIONS · SLIGHTLY HIGHER GPU/VRAM".into(), ImpactLevel::Warm)
                    } else {
                        ("EXPERIMENTAL · OFF BY DEFAULT (nvngx_dlssd.dll READY)".into(), ImpactLevel::Neutral)
                    }),
                    kind: RowKind::Toggle(cfg.ray_reconstruction),
                });
            }
            rows.extend([
                UiRow {
                    id: RowId::DepthOfField,
                    label: "Depth of Field".into(),
                    desc_title: "CAMERA FOCUS & AIMING BLUR (LIVE IN F10)".into(),
                    desc_body: if adv {
                        "Controls build 1.0.2.1 CDepthOfField runtime mode (depth_of_field = on/off, Legend 453b50ef). Turning Off removes heavy foreground blur on the character during ADS so Frame Generation optical flow stays crisp.".into()
                    } else {
                        "Blurs the foreground character and distant background when aiming or in cutscenes. Turn OFF if aiming feels wobbly or blurry with Frame Generation on. Also toggleable live in F10.".into()
                    },
                    impact: Some(if cfg.depth_of_field {
                        ("CONSOLE STANDARD · ON BY DEFAULT".into(), ImpactLevel::Neutral)
                    } else {
                        ("CRISPER AIMING · REDUCES FG CHARACTER WOBBLE".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Toggle(cfg.depth_of_field),
                },
                UiRow {
                    id: RowId::Hdr,
                    label: "HDR10 Output".into(),
                    desc_title: "HIGH DYNAMIC RANGE (HDR10)".into(),
                    desc_body: if adv {
                        "Enables native 10-bit PQ HDR swapchain output (LARP_HDR=1; requires Windows HDR enabled on your monitor). Negligible GPU overhead.".into()
                    } else {
                        "Enables richer highlights and deeper shadows on HDR monitors and TVs. Make sure Windows HDR is turned on first. Does not increase PC heat.".into()
                    },
                    impact: Some(("NEGLIGIBLE GPU & TEMP IMPACT".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Toggle(cfg.hdr),
                },
                UiRow {
                    id: RowId::PedDensity,
                    label: "Crowd / NPC Density".into(),
                    desc_title: "PEDESTRIAN & CROWD DENSITY (LIVE IN F10)".into(),
                    desc_body: if adv {
                        "Scales ambient & scenario pedestrian population (0%–200%, default 100%). Raising >100% multiplies CPU AI/animation ticks and draw calls, raising CPU temps. Live in F10.".into()
                    } else {
                        "Controls how crowded sidewalks and beaches are. 100% matches console. Lowering cools your CPU and boosts FPS in busy areas; going above 100% adds CPU heat.".into()
                    },
                    impact: Some(ped_impact),
                    kind: RowKind::Picker {
                        value: cfg.ped_density.clone(),
                        count: crate::config::DENSITY_CHOICES.len(),
                    },
                },
                UiRow {
                    id: RowId::VehicleDensity,
                    label: "Traffic / Vehicle Density".into(),
                    desc_title: "TRAFFIC & CAR DENSITY (LIVE IN F10)".into(),
                    desc_body: if adv {
                        "Scales ambient & parked vehicle density (0%–200%, default 100%). Raising >100% increases CPU physics/AI, VRAM, and GPU draw load, raising temps. Live in F10.".into()
                    } else {
                        "Controls how many cars fill the roads. 100% matches console. Lowering eases CPU & GPU heat during fast driving or shootouts; raising above 100% increases load.".into()
                    },
                    impact: Some(veh_impact),
                    kind: RowKind::Picker {
                        value: cfg.vehicle_density.clone(),
                        count: crate::config::DENSITY_CHOICES.len(),
                    },
                },
                UiRow {
                    id: RowId::ResetConsoleDefaults,
                    label: "Console Graphics Standard".into(),
                    desc_title: "AUTHENTIC XBOX SERIES X / SERIES S STANDARD".into(),
                    desc_body: if adv {
                        "Resets all hidden engine overrides in settings.ini (taa, object_detail_distance, shadows, trees, water, volumetrics) back to `default` and densities to 100%, keeping resolution, upscaler, FG, HDR, and saves untouched.".into()
                    } else {
                        "Ensures the game uses the authentic stock Xbox Series X / Series S visuals (TAA, foliage, LOD distance, shadows, water). Click Reset if you tested F10 tweaks and want clean console defaults back — keeps your saves, resolution, and upscaler.".into()
                    },
                    impact: Some((
                        if cfg.custom_f10_overrides == 0 {
                            "CLEAN CONSOLE STANDARD ACTIVE".into()
                        } else {
                            format!("{} CUSTOM F10 OVERRIDE(S) DETECTED", cfg.custom_f10_overrides)
                        },
                        if cfg.custom_f10_overrides == 0 {
                            ImpactLevel::Cool
                        } else {
                            ImpactLevel::Warm
                        },
                    )),
                    kind: RowKind::ActionButton {
                        value: if cfg.custom_f10_overrides == 0 {
                            "Authentic Console Default".into()
                        } else {
                            format!("{} Custom Override(s)", cfg.custom_f10_overrides)
                        },
                        button: "RESET TO STOCK".into(),
                        action: Action::ResetConsoleDefaults,
                        ok: cfg.custom_f10_overrides == 0,
                    },
                },
            ]);
            rows
        }
        Tab::Engine => {
            let preload_n = cfg.effective_preload_threads(hw);
            let preload_impact = match cfg.preload_threads.as_str() {
                "low" => (format!("CPU TEMPS: COOLEST & QUIET ({preload_n} THREADS · LAPTOP SAFE)"), ImpactLevel::Cool),
                "high" => (format!("TEMP WARNING: HIGH CPU HEAT ({preload_n} THREADS · 80–90°C)"), ImpactLevel::Warm),
                "max" => (format!("TEMP WARNING: VERY HOT CPU LOAD ({preload_n} THREADS · 90–100°C)"), ImpactLevel::Hot),
                _ => (format!("CPU TEMPS: SAFE & BALANCED ({preload_n} THREADS · RECOMMENDED)"), ImpactLevel::Cool),
            };
            let mut rows = Vec::new();
            rows.push(UiRow {
                id: RowId::PreloadThreads,
                label: "Shader Compile CPU Load".into(),
                desc_title: "STARTUP SHADER COMPILE SPEED VS CPU HEAT".into(),
                desc_body: if adv {
                    format!(
                        "Sets LARP_PRELOAD_THREADS={preload_n} for startup D3D12 shader compilation (AMD auto-capped at 8 for amdxc64 stability). Cool & Balanced avoids 95°C+ AVX2 thermal spikes with minimal wait difference."
                    )
                } else {
                    "Controls how hard your CPU works when building shaders during startup. Cool & Balanced keeps CPU temperatures safe with nearly the same loading speed. Fast and Max run your CPU much hotter.".into()
                },
                impact: Some(preload_impact),
                kind: RowKind::Picker {
                    value: cfg.preload_threads_label(hw),
                    count: 4,
                },
            });
            if is_nvidia {
                rows.push(UiRow {
                    id: RowId::ReflexSleep,
                    label: "Low-Latency Pacing Boost".into(),
                    desc_title: "NVIDIA FRAME FEEDING (REFLEX SLEEP)".into(),
                    desc_body: if adv {
                        "Recommended OFF (LARP_REFLEX_SLEEP=0). Keeps Reflex + PCL markers active for DLSS-G while skipping the redundant 7–11 ms CPU sleep (+4–6 FPS). Tip: keep F10 Reflex on 'On', not 'Boost' (Boost locks max GPU clock in menus).".into()
                    } else {
                        "Recommended Fast. Removes an unnecessary wait between frames for +4–6 extra FPS. Tip: in the F10 menu, leave NVIDIA Reflex on 'On' instead of 'Boost' to keep menu temperatures cooler.".into()
                    },
                    impact: Some(if cfg.reflex_sleep_off {
                        ("+4–6 BASE FPS · SLIGHTLY HIGHER GPU UTILIZATION".into(), ImpactLevel::Warm)
                    } else {
                        ("SLIGHTLY COOLER GPU · 4–6 LOWER BASE FPS".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Picker {
                        value: if cfg.reflex_sleep_off { "Fast (Recommended)".into() } else { "Standard (Cooler)".into() },
                        count: 2,
                    },
                });
            } else if is_amd {
                rows.push(UiRow {
                    id: RowId::AntiLag2,
                    label: "AMD Anti-Lag 2 (Low Latency)".into(),
                    desc_title: "AMD RADEON ANTI-LAG 2 (LOW LATENCY)".into(),
                    desc_body: if adv {
                        "Integrates AMD's official DX12 Anti-Lag 2.0 SDK (amdxc64.dll IAmdExtAntiLagApi) before each game tick and tags real vs interpolated FSR Frame Generation presents. Synced with F10 -> Frames -> AMD Anti-Lag 2 (LARP_ANTILAG2=1).".into()
                    } else {
                        "AMD's official low-latency mode — reduces input delay so aiming and driving feel much snappier, including when FSR Frame Generation is enabled. Requires AMD Adrenalin 24.5.1+ (RX 5000+). Zero extra heat.".into()
                    },
                    impact: Some(if cfg.amd_anti_lag2 {
                        ("LOWER INPUT LAG · FSR FG READY · NO EXTRA HEAT".into(), ImpactLevel::Cool)
                    } else {
                        ("OFF · HIGHER INPUT DELAY (ESPECIALLY WITH FSR FG)".into(), ImpactLevel::Neutral)
                    }),
                    kind: RowKind::Toggle(cfg.amd_anti_lag2),
                });
            }
            rows.extend([
                UiRow {
                    id: RowId::FeedDirect,
                    label: "Fast GPU Memory Transfer".into(),
                    desc_title: "DIRECT GPU MEMORY UPLOAD (REBAR)".into(),
                    desc_body: if adv {
                        "Sets LARP_FEED_DIRECT=1 to map the fed graphics heap directly into CPU-visible VRAM on Resizable BAR GPUs, eliminating copy-queue stalls.".into()
                    } else {
                        "Sends graphics data straight to your graphics card faster on modern PCs, cutting micro-stutters with zero extra heat. Leave On unless troubleshooting.".into()
                    },
                    impact: Some(("REDUCES STUTTER · NO EXTRA HEAT".into(), ImpactLevel::Cool)),
                    kind: RowKind::Toggle(cfg.feed_direct),
                },
                UiRow {
                    id: RowId::ShaderSuite,
                    label: "Optimized Shaders".into(),
                    desc_title: if is_amd {
                        "OPTIMIZED SHADERS (DEFAULT OFF ON AMD)".into()
                    } else {
                        "HURRICANE OPTIMIZED SHADERS".into()
                    },
                    desc_body: if adv {
                        if is_amd {
                            "Default OFF on AMD (disables LARP_FAST_LEGACY_MUL / FP16 to prevent RDNA 4 / FSR 4 red reflection fireflies). Changing triggers a one-time shader recompile.".into()
                        } else {
                            "Enables bit-exact NVIDIA FMax/FMin, smart FFMA fusion, native SM 6.2 FP16, and Wave32 barrier optimization (scoped cleanly in cache).".into()
                        }
                    } else if is_amd {
                        "Keep OFF on AMD graphics cards — prevents bright red flickering on small reflections. Changing this rebuilds shaders once on next launch.".into()
                    } else {
                        "Uses cleaner, faster graphics shaders tuned for NVIDIA cards for smoother frame rates and slightly better efficiency. Leave On.".into()
                    },
                    impact: Some(if is_amd && cfg.shader_suite {
                        ("WARNING: MAY CAUSE RED REFLECTION FLICKER ON AMD".into(), ImpactLevel::Hot)
                    } else {
                        ("SMOOTHER FPS · BETTER GPU EFFICIENCY".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Toggle(cfg.shader_suite),
                },
                UiRow {
                    id: RowId::AsyncCompute,
                    label: "Async Compute (Experimental)".into(),
                    desc_title: "EXPERIMENTAL ASYNC COMPUTE".into(),
                    desc_body: if adv {
                        "Default OFF (8 subrender workers on 1 DIRECT queue — fastest & cleanest). ON keeps 5 workers + a hardware COMPUTE queue, tripling submissions/frame and risking vegetation/LOD flicker.".into()
                    } else {
                        "Keep OFF (fastest & most stable). Turning this ON uses an experimental graphics path that lowers FPS and can make trees or shadows flicker.".into()
                    },
                    impact: Some(if cfg.async_compute_mode {
                        ("WARNING: LOWER FPS & POSSIBLE VISUAL FLICKER".into(), ImpactLevel::Hot)
                    } else {
                        ("OFF IS FASTEST & MOST STABLE".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Toggle(cfg.async_compute_mode),
                },
                UiRow {
                    id: RowId::KeptMips,
                    label: "Texture Memory Cache".into(),
                    desc_title: "TEXTURE MEMORY CACHE (VRAM)".into(),
                    desc_body: if adv {
                        "LARP_KEPT_MIPS_MB: VRAM reserved for recently streamed texture mipmaps to prevent 180-degree camera churn. Auto picks 6144 MB (24 GB), 2560 MB (12–16 GB), or 1024 MB (8 GB).".into()
                    } else {
                        "Keeps nearby textures loaded in graphics memory so turning the camera fast stays smooth without pop-in. Leave on Auto so it fits your graphics card safely.".into()
                    },
                    impact: Some(("USES VRAM ONLY · NO EXTRA GPU HEAT".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Picker {
                        value: if cfg.kept_mips_override == "auto" {
                            format!("Auto ({} MB)", cfg.effective_kept_mips_mb(hw))
                        } else {
                            format!("{} MB", cfg.kept_mips_override)
                        },
                        count: 5,
                    },
                },
                UiRow {
                    id: RowId::StreamBudget,
                    label: "VRAM Safety Cap".into(),
                    desc_title: "GRAPHICS MEMORY SAFETY CAP".into(),
                    desc_body: if adv {
                        "Optional ceiling (MB) on the title's streamed texture & geometry pool in options.ini (--stream-budget). Leave Default unless VRAM overflows on 8 GB GPUs.".into()
                    } else {
                        "Limits how much graphics memory the game can use for textures and buildings. Leave on Default unless you have an 8 GB card that runs out of memory.".into()
                    },
                    impact: Some(("PREVENTS VRAM CRASHES ON 8 GB CARDS".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Picker {
                        value: if cfg.stream_budget == "default" { "Default".into() } else { format!("{} MB", cfg.stream_budget) },
                        count: 5,
                    },
                },
                UiRow {
                    id: RowId::AudioBuffer,
                    label: "Audio Buffer (Anti-Crackle)".into(),
                    desc_title: "SPATIAL AUDIO RING BUFFER (ANTI-CRACKLE)".into(),
                    desc_body: if adv {
                        "Controls [layer] audio_buffer (256-sample blocks at 48 kHz) alongside MMCSS Pro Audio + inline mix + underrun fix (Legend 45a628a0). Auto selects 85 ms on <=18 GiB RAM or <=12 title threads, else 43 ms.".into()
                    } else {
                        "Prevents audio crackling and popping on laptops, Bluetooth headphones, or USB DACs. Auto picks the right buffer for your PC; raise to High (85 ms) or Safe (128 ms) if you still hear crackles.".into()
                    },
                    impact: Some(("ZERO GPU/FPS COST · ELIMINATES AUDIO CRACKLE".into(), ImpactLevel::Cool)),
                    kind: RowKind::Picker {
                        value: match cfg.audio_buffer.as_str() {
                            "low" => "Low (21 ms)".into(),
                            "normal" => "Normal (43 ms)".into(),
                            "high" => "High (85 ms)".into(),
                            "safe" => "Safe (128 ms)".into(),
                            _ => "Auto (Recommended)".into(),
                        },
                        count: 5,
                    },
                },
                UiRow {
                    id: RowId::AudioForceStereo,
                    label: "Force Stereo Audio (DAC Fix)".into(),
                    desc_title: "PLAIN 2-CHANNEL STEREO AUDIO".into(),
                    desc_body: if adv {
                        "Sets LARP_AUDIO_FORCE_STEREO=1 so the title's spatial audio initializer uses 2-channel stereo instead of multi-object surround. Fixes crackling on Focusrite / USB DACs.".into()
                    } else {
                        "Switches game sound to clean 2-channel stereo. Leave OFF unless you hear buzzing, crackling, or robotic audio on a USB audio interface (like Focusrite) or headphones.".into()
                    },
                    impact: Some(("NO PERFORMANCE OR TEMP IMPACT".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Toggle(cfg.audio_force_stereo),
                },
                UiRow {
                    id: RowId::DiagnosticsMode,
                    label: "Detailed Performance Log".into(),
                    desc_title: "BENCHMARK & TIMING LOG".into(),
                    desc_body: if adv {
                        "Enables LARP_CARD_TIMES=1 + LARP_SUBMIT_STATS=1 in logs\\play.log for deep frame-pacing diagnostics. Adds slight CPU logging overhead; keep Off for normal play.".into()
                    } else {
                        "Writes extra timing info into logs\\play.log for troubleshooting or sharing bug reports. Keep OFF during normal play for best performance.".into()
                    },
                    impact: Some(if cfg.diagnostics_mode {
                        ("SLIGHT CPU LOGGING OVERHEAD (FOR DEBUGGING)".into(), ImpactLevel::Warm)
                    } else {
                        ("OFF FOR MAXIMUM GAMEPLAY SPEED".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Toggle(cfg.diagnostics_mode),
                },
            ]);
            if cfg.pgo_gen_exe().is_file() || cfg.pgo_gen_mode {
                rows.push(UiRow {
                    id: RowId::PgoGenMode,
                    label: "PGO Profile Capture Mode".into(),
                    desc_title: "PGO-GEN PROFILE CAPTURE".into(),
                    desc_body: "Temporarily swaps in the PGO profiling engine binary to capture fresh .profraw telemetry, then auto-restores on exit.".into(),
                    impact: Some(("DEVELOPER BUILD TOOL · LOWER FPS WHILE CAPTURING".into(), ImpactLevel::Warm)),
                    kind: RowKind::Toggle(cfg.pgo_gen_mode),
                });
            }
            rows
        }
        Tab::Builds => {
            let active_build_txt = cfg
                .archived_builds
                .iter()
                .find(|b| b.is_active)
                .map(|b| format!("Active: {}", b.label))
                .unwrap_or_else(|| format!("{} archived", cfg.archived_builds.len()));
            let sel_build_txt = cfg
                .archived_builds
                .get(cfg.selected_build)
                .map(|b| if b.is_active { format!("{} [ACTIVE]", b.label) } else { b.label.clone() })
                .unwrap_or_else(|| "None archived yet".into());
            let sel_backup_txt = cfg
                .save_backups
                .get(cfg.selected_backup)
                .map(|b| b.label.clone())
                .unwrap_or_else(|| "No backups yet".into());
            let cache_warm = cfg.cache_pipelines_mb > 0 || cfg.cache_shaders_mb > 0;
            let cache_txt = if cfg.cache_pipelines_mb > 1 {
                format!("Warm ({} MB index)", cfg.cache_pipelines_mb)
            } else if cache_warm {
                "Warm (Cached)".into()
            } else {
                "Empty (First boot)".into()
            };
            let (upd_val, upd_btn, upd_act, upd_ok, upd_desc) = match update_state {
                crate::updater::UpdateState::Idle => (
                    format!("{BUILD_TAG} · GitHub Releases"),
                    "CHECK NOW".to_owned(),
                    Action::CheckUpdates,
                    true,
                    "Checks GitHub for a newer Hurricane update. Automatically downloads and installs the latest build while keeping all your saves, mods, and settings untouched.".to_owned(),
                ),
                crate::updater::UpdateState::Checking => (
                    "Checking GitHub Releases...".to_owned(),
                    "CHECKING".to_owned(),
                    Action::CheckUpdates,
                    false,
                    "Contacting GitHub Releases over HTTPS to check for a newer version...".to_owned(),
                ),
                crate::updater::UpdateState::UpToDate(tag) => (
                    format!("Up to date ({tag})"),
                    "CHECK NOW".to_owned(),
                    Action::CheckUpdates,
                    true,
                    format!("You are already running the latest release ({tag}). Click CHECK NOW anytime to re-check."),
                ),
                crate::updater::UpdateState::Available(rel) => {
                    let mb = rel.size_bytes as f64 / 1_048_576.0;
                    let sz = if mb >= 1.0 { format!(" ({mb:.0} MB)") } else { String::new() };
                    (
                        format!("{} available{sz}", rel.tag),
                        "UPDATE NOW".to_owned(),
                        Action::InstallUpdate,
                        true,
                        format!(
                            "New release {} is ready! Click UPDATE NOW to download {} and install automatically (keeps all saves, caches, and settings untouched).",
                            rel.tag, rel.asset_name
                        ),
                    )
                }
                crate::updater::UpdateState::Downloading(msg) => (
                    msg.clone(),
                    "UPDATING".to_owned(),
                    Action::CheckUpdates,
                    false,
                    "Downloading and installing the latest Hurricane release from GitHub. Do not close the launcher until finished.".to_owned(),
                ),
                crate::updater::UpdateState::Installed(msg) => (
                    msg.clone(),
                    "CHECK NOW".to_owned(),
                    Action::CheckUpdates,
                    true,
                    "Update installed cleanly! Your previous version was archived so you can roll back anytime from Archived Engine Build.".to_owned(),
                ),
                crate::updater::UpdateState::Error(msg) => (
                    msg.clone(),
                    "RETRY".to_owned(),
                    Action::CheckUpdates,
                    false,
                    "Could not reach GitHub Releases (repo may be private or offline). Click RETRY to try again, or use Import Build below for offline .zip updates.".to_owned(),
                ),
            };
            vec![
                UiRow {
                    id: RowId::GitHubUpdate,
                    label: "Hurricane Updates (1-Click)".into(),
                    desc_title: "1-CLICK GITHUB AUTO-UPDATER".into(),
                    desc_body: upd_desc,
                    impact: None,
                    kind: RowKind::ActionButton {
                        value: upd_val,
                        button: upd_btn,
                        action: upd_act,
                        ok: upd_ok,
                    },
                },
                UiRow {
                    id: RowId::ImportBuild,
                    label: "Import Build (.zip / .exe)".into(),
                    desc_title: "OFFLINE BUILD IMPORTER (ZERO DATA LOSS)".into(),
                    desc_body: "Pick any Hurricane or compatible community release .zip or .exe file. Automatically backs up your current version and keeps all saves, shader caches, mods, and settings 100% safe.".into(),
                    impact: None,
                    kind: RowKind::ActionButton {
                        value: active_build_txt,
                        button: "IMPORT".into(),
                        action: Action::ImportBuildFile,
                        ok: cfg.larp_exe_valid(),
                    },
                },
                UiRow {
                    id: RowId::SelectArchivedBuild,
                    label: "Archived Engine Build".into(),
                    desc_title: "BROWSE SAVED VERSIONS".into(),
                    desc_body: "Open the list of previously installed versions so you can compare or roll back anytime in one click.".into(),
                    impact: None,
                    kind: RowKind::Picker {
                        value: sel_build_txt,
                        count: cfg.archived_builds.len(),
                    },
                },
                UiRow {
                    id: RowId::ApplyArchivedBuild,
                    label: "Switch Active Build".into(),
                    desc_title: "1-CLICK VERSION ROLLBACK".into(),
                    desc_body: "Switches to the archived version selected above (automatically backing up your current one first). Ideal for rolling back after testing a new update.".into(),
                    impact: None,
                    kind: RowKind::ActionButton {
                        value: format!("{} archived in bin\\", cfg.archived_builds.len()),
                        button: "SWITCH".into(),
                        action: Action::SwitchArchivedBuild,
                        ok: !cfg.archived_builds.is_empty(),
                    },
                },
                UiRow {
                    id: RowId::BackupSaves,
                    label: "Backup Saves Now".into(),
                    desc_title: "CREATE SAVE-GAME SNAPSHOT".into(),
                    desc_body: "Creates a timestamped backup copy of all your current game saves so you can safely restore them anytime.".into(),
                    impact: None,
                    kind: RowKind::ActionButton {
                        value: format!("{} saves · {} backups", cfg.save_file_count, cfg.save_backups.len()),
                        button: "BACKUP".into(),
                        action: Action::BackupSavesNow,
                        ok: cfg.save_file_count > 0,
                    },
                },
                UiRow {
                    id: RowId::SelectSaveBackup,
                    label: "Save Backup Snapshot".into(),
                    desc_title: "BROWSE SAVE SNAPSHOTS".into(),
                    desc_body: "Browse your timestamped save-game backups (newest first) and restore any snapshot safely.".into(),
                    impact: None,
                    kind: RowKind::Picker {
                        value: sel_backup_txt,
                        count: cfg.save_backups.len(),
                    },
                },
                UiRow {
                    id: RowId::RestoreBackup,
                    label: "Restore Selected Backup".into(),
                    desc_title: "RESTORE SAVE SNAPSHOT".into(),
                    desc_body: "Restores the selected save snapshot. Automatically backs up your current saves first so nothing is ever lost.".into(),
                    impact: None,
                    kind: RowKind::ActionButton {
                        value: format!("{} backup(s) available", cfg.save_backups.len()),
                        button: "RESTORE".into(),
                        action: Action::RestoreSaveBackup,
                        ok: !cfg.save_backups.is_empty(),
                    },
                },
                UiRow {
                    id: RowId::ExportSaves,
                    label: "Export Saves (.zip)".into(),
                    desc_title: "EXPORT PORTABLE SAVE ARCHIVE (.ZIP)".into(),
                    desc_body: "Packs all your current game saves into a single portable .zip file for safe keeping or moving to another PC.".into(),
                    impact: None,
                    kind: RowKind::ActionButton {
                        value: if cfg.save_file_count > 0 { format!("{} files ready", cfg.save_file_count) } else { "No saves yet".into() },
                        button: "EXPORT".into(),
                        action: Action::ExportSavesZip,
                        ok: cfg.save_file_count > 0,
                    },
                },
                UiRow {
                    id: RowId::ClearCache,
                    label: "Shader & Pipeline Cache".into(),
                    desc_title: "SAFE SHADER CACHE RESET".into(),
                    desc_body: "Clears compiled shaders ONLY (fixes graphical glitches after a GPU driver update). Never touches your saves, mods, or settings. Next boot will recompile shaders.".into(),
                    impact: Some(("NEXT STARTUP WILL RECOMPILE SHADERS".into(), ImpactLevel::Warm)),
                    kind: RowKind::ActionButton {
                        value: cache_txt,
                        button: "CLEAR".into(),
                        action: Action::ClearShaderCache,
                        ok: cache_warm,
                    },
                },
            ]
        }
        Tab::Mods => {
            if cfg.mods.is_empty() {
                vec![UiRow {
                    id: RowId::EmptyMods,
                    label: "No .asi mods found in mods\\".into(),
                    desc_title: "ASI MOD LOADER".into(),
                    desc_body: "Drop .asi mods (like Kerosene.asi) and ViceHook.dll into the mods\\ folder beside Hurricane.exe, then click Refresh Mods.".into(),
                    impact: None,
                    kind: RowKind::Info("Empty".into()),
                }]
            } else {
                cfg.mods
                    .iter()
                    .enumerate()
                    .map(|(idx, m)| UiRow {
                        id: RowId::ModItem(idx),
                        label: m.name.clone(),
                        desc_title: m.name.to_ascii_uppercase(),
                        desc_body: if m.enabled {
                            "Enabled — loads automatically when the game starts. Click to disable without deleting the file.".into()
                        } else {
                            "Disabled — skipped on launch. Click to turn back on.".into()
                        },
                        impact: None,
                        kind: RowKind::ModToggle { enabled: m.enabled },
                    })
                    .collect()
            }
        }
        Tab::Credits => vec![
            UiRow {
                id: RowId::CreditHurricane,
                label: "Hurricane — Flower in a Hurricane".into(),
                desc_title: "HURRICANE · COMMUNITY BUILD BY -KHAM-".into(),
                desc_body: "Maintained by -Kham- alongside Google Gemini (v1 to v73) with one goal: giving the community the most stable, clean, and playable PC build possible — backed by real telemetry, fresh PGO, and safe defaults out of the box. Hurricane accepts zero donations for both legal and moral reasons: modding should stay free.".into(),
                impact: Some(("100% FREE · NO DONATIONS · GPL-3.0-OR-LATER".into(), ImpactLevel::Cool)),
                kind: RowKind::Info("-Kham- · Community Build".into()),
            },
            UiRow {
                id: RowId::CreditFoundations,
                label: "Upstream Foundations".into(),
                desc_title: "OPEN-SOURCE FOUNDATIONS".into(),
                desc_body: "Standing on the shoulders of the pioneers who cracked this open first: LarpCity (larpcity/larp, GPL-3.0-or-later), CNF, Marvisak (VIctory), Darner (TrustNo1), VODKA (skuza-oss), vodka-rdna (VGLALALA), Legend (fixafail), funk-larp (funkyraptorzz), and XCL (ivall, GPL-2.0 reference).".into(),
                impact: Some(("HUGE THANKS TO EVERY UPSTREAM PIONEER".into(), ImpactLevel::Cool)),
                kind: RowKind::Info("LarpCity · CNF · Darner · VODKA · Legend · XCL".into()),
            },
            UiRow {
                id: RowId::CreditCoreGpu,
                label: "Core GPU, Shaders & Stability".into(),
                desc_title: "CORE ENGINE, SHADERS & MEMORY CONTRIBUTORS".into(),
                desc_body: "@vanya890, @ZerefDragnee1l, @Kal0s-design, @weidana678-star, @snakeed, @erdtreefaithful, @yyc160, @kadiratesdev, @ambrosia-works, @Lakanya, @smacket-dev, @prikhi, @SteamEngineAmur, @ExzoTikStyle, @unluckiestly, @mikakod, @az1111mb, @HolyRoses, @DriifterSelf, @Logan1h, @iws322112, @rtho782, @kirksw, @talfour, @Sans0001010, @owsware, @Bud-Open, @SousaTrashBin, @s3lverd, @startRED, @byburak3525, and Mitto.".into(),
                impact: Some(("32 COMMUNITY ENGINE & SHADER CONTRIBUTORS".into(), ImpactLevel::Neutral)),
                kind: RowKind::Info("32 Contributors".into()),
            },
            UiRow {
                id: RowId::CreditAmdLinux,
                label: "AMD RDNA, Community Forks & Linux".into(),
                desc_title: "AMD RDNA, COMMUNITY FORKS & PROTON / LINUX".into(),
                desc_body: "@Dyll-Dot, @Skilletz-ttv, @Spo7ty, @iceboerg00 (larp-amd), @Bov3rs (larp-amd), @Zelbrad (VIda-LARP), @skuza-oss (VODKA), @VGLALALA (vodka-rdna), @StormicK, @MrStuffnStuff, @cadae, and @r32601366.".into(),
                impact: Some(("12 AMD, FORK & LINUX / STEAMOS CONTRIBUTORS".into(), ImpactLevel::Neutral)),
                kind: RowKind::Info("12 Contributors".into()),
            },
            UiRow {
                id: RowId::CreditInputUi,
                label: "Controls, Input, Ultrawide & UI".into(),
                desc_title: "INPUT, FIRST-PERSON, ULTRAWIDE & UI CONTRIBUTORS".into(),
                desc_body: "@Stygia, @greedtv92, @IndianStalker, @Kassadd, @860776819, @Logard0, @Lynat1k, @Wraithstalker90, @H-Bole, @Magn-coder, @SheppardX, @Omnicrash, and @compl3xity1337.".into(),
                impact: Some(("13 CONTROLS, 1P, UI & LOCALISATION CONTRIBUTORS".into(), ImpactLevel::Neutral)),
                kind: RowKind::Info("13 Contributors".into()),
            },
            UiRow {
                id: RowId::CreditTesters,
                label: "Moderators & Playtesters".into(),
                desc_title: "COMMUNITY MODERATORS & HARDWARE TESTERS".into(),
                desc_body: "Deep thanks to Xinsys, NotPecunia, and our dedicated AMD and NVIDIA playtesters whose real-world logs, shader captures, and feedback squashed audio glitches, VRAM limits, and thermal spikes.".into(),
                impact: Some(("TESTED ACROSS AMD & NVIDIA HARDWARE".into(), ImpactLevel::Cool)),
                kind: RowKind::Info("AMD & NVIDIA Community".into()),
            },
            UiRow {
                id: RowId::CreditRepoLink,
                label: "Hurricane GitHub & Releases".into(),
                desc_title: "HURRICANE SOURCE CODE & RELEASES".into(),
                desc_body: "Opens the Hurricane repository on GitHub in your browser for source code, changelogs, release notes, and issue tracking. Contains zero game files and zero copyrighted art.".into(),
                impact: None,
                kind: RowKind::ActionButton {
                    value: "github.com/Kham-Dev/Hurricane".into(),
                    button: "OPEN".into(),
                    action: Action::OpenHurricaneGitHub,
                    ok: true,
                },
            },
            UiRow {
                id: RowId::CreditUpstreamLink,
                label: "Upstream Project (LarpCity)".into(),
                desc_title: "UPSTREAM GPL-3.0 REPOSITORY".into(),
                desc_body: "Opens the upstream LarpCity open-source repository on GitHub. All community attribution and GPL-3.0-or-later licensing are preserved cleanly.".into(),
                impact: None,
                kind: RowKind::ActionButton {
                    value: "github.com/larpcity/larp".into(),
                    button: "OPEN".into(),
                    action: Action::OpenUpstreamGitHub,
                    ok: true,
                },
            },
        ],
    }
}

/// Builds the live, vendor-adaptive PC Setup & System Health check rows.
fn build_setup_rows(
    cfg: &LauncherConfig,
    hw: &HardwareInfo,
    heap: HeapStatus,
    setup: &crate::setup::PcSetupReport,
) -> Vec<UiRow> {
    use crate::hw::GpuVendor;
    use crate::setup::CheckLevel;

    let vendor_lbl = hw.vendor.label();
    let driver_lvl = setup.driver_level();
    let driver_val = setup
        .driver_version
        .as_deref()
        .map(|v| format!("Version {v}"))
        .unwrap_or_else(|| "Not detected".to_owned());

    let pf_lvl = setup.pagefile_level(hw);
    let pf_val = if setup.pagefile_system_managed {
        format!("System managed · {} GB commit", hw.commit_gb)
    } else {
        format!("Fixed · {} GB commit", hw.commit_gb)
    };

    let (vr_label, vr_title, vr_body, vr_val, vr_act) = match hw.vendor {
        GpuVendor::Nvidia => match heap {
            HeapStatus::Ok(mb) => (
                "NVIDIA Shader Cache Profile",
                "NVIDIA DRIVER SHADER HEAP",
                format!("Driver shader heap is raised to {mb} MiB for larp-hurricane.exe, preventing random 0x887A0005 device resets during heavy world streaming."),
                format!("{mb} MiB raised"),
                None,
            ),
            HeapStatus::Low(mb) => (
                "NVIDIA Shader Cache Profile",
                "NVIDIA DRIVER SHADER HEAP (ACTION NEEDED)",
                format!("Your NVIDIA shader heap is still at the {mb} MiB driver default. Click FIX NOW to automatically raise it for larp-hurricane.exe (one-time Windows Admin prompt) and eliminate 0x887A0005 device-lost crashes."),
                format!("{mb} MiB default"),
                Some(("FIX NOW".into(), Action::FixNvidiaHeap)),
            ),
            HeapStatus::Checking => (
                "NVIDIA Shader Cache Profile",
                "CHECKING NVIDIA SHADER HEAP...",
                "Probing the active NVIDIA driver profile for larp-hurricane.exe in the background.".into(),
                "Checking…".into(),
                None,
            ),
            _ => (
                "NVIDIA Shader Cache Profile",
                "NVIDIA DRIVER SHADER HEAP",
                "Could not verify the NVIDIA shader heap profile automatically. Click FIX NOW to apply the recommended shader heap profile.".into(),
                "Unverified".into(),
                Some(("FIX NOW".into(), Action::FixNvidiaHeap)),
            ),
        },
        GpuVendor::Amd => (
            "AMD FSR & Anti-Lag 2 Runtime",
            "AMD FIDELITYFX & ANTI-LAG 2 READINESS",
            if setup.runtime_missing.is_empty() && setup.amd_antilag2_dll {
                "All bundled AMD FidelityFX FSR 4/3.1 + Frame Generation DLLs and system Adrenalin Anti-Lag 2 (amdxc64.dll) are present and ready.".into()
            } else if !setup.runtime_missing.is_empty() {
                format!("Missing bundled FSR runtime files: {}. Re-extract the Hurricane portable ZIP to restore bin\\fsr\\.", setup.runtime_missing.join(", "))
            } else {
                "Bundled FSR DLLs are present, but amdxc64.dll (AMD Anti-Lag 2 DX12 SDK) was not found in System32. Updating AMD Adrenalin drivers enables native Anti-Lag 2.".into()
            },
            if setup.runtime_missing.is_empty() && setup.amd_antilag2_dll {
                "FSR + Anti-Lag 2 ready".into()
            } else if setup.runtime_missing.is_empty() {
                "FSR ready · update Adrenalin".into()
            } else {
                format!("{} missing", setup.runtime_missing.len())
            },
            None,
        ),
        _ => (
            "Graphics & Upscaler Runtimes",
            "DIRECTX 12, SDL3 & FSR RUNTIMES",
            if setup.runtime_missing.is_empty() {
                "DirectX 12 Agility SDK (D3D12Core.dll), SDL3.dll, and FSR upscaler DLLs are all installed cleanly.".into()
            } else {
                format!("Missing runtime files: {}. Re-extract the full Hurricane portable ZIP.", setup.runtime_missing.join(", "))
            },
            if setup.runtime_missing.is_empty() { "All DLLs present".into() } else { format!("{} missing", setup.runtime_missing.len()) },
            None,
        ),
    };
    let vr_lvl = setup.vendor_runtime_level(hw, heap);

    let hags_lvl = setup.hags_level(hw);
    let hags_val = match setup.hags_enabled {
        Some(true) => "On (enabled)".into(),
        Some(false) => "Off (disabled)".into(),
        None => "Unknown".into(),
    };
    let hags_act = if setup.hags_enabled != Some(true) {
        Some(("SETTINGS".into(), Action::OpenHagsSettings))
    } else {
        None
    };

    let gf_lvl = setup.game_files_level(cfg);
    let gf_val = if cfg.game_dir_valid() && cfg.larp_exe_valid() {
        "Verified ready".into()
    } else if !cfg.larp_exe_valid() {
        "Missing bin\\larp-hurricane.exe".into()
    } else {
        "Game folder not set".into()
    };
    let gf_act = if !cfg.game_dir_valid() {
        Some(("BROWSE".into(), Action::BrowseGameDir))
    } else {
        None
    };

    let sh_lvl = setup.shaders_level();
    let sh_val = if setup.shader_dxil_count == 0 {
        "Missing shader-replace\\".into()
    } else if setup.shader_defines_nonempty {
        "Stale shader-replace.defines".into()
    } else if !setup.shader_foreign_dirs.is_empty() {
        format!("{} files · foreign pack", setup.shader_dxil_count)
    } else {
        format!("Clean ({} DXIL · {} heap)", setup.shader_dxil_count, setup.shader_heap_count)
    };

    let rem_lvl = setup.remappers_level();
    let rem_val = if setup.remappers.is_empty() {
        "None running".into()
    } else {
        setup.remappers.join(", ")
    };

    let mem_lvl = setup.memory_disk_level(hw);
    let mem_val = if !setup.runtime_missing.is_empty() {
        format!("Missing {}", setup.runtime_missing[0])
    } else {
        format!("{} GB RAM · {} GB free", hw.ram_gb, setup.disk_free_gb)
    };

    let impact_for = |lvl: CheckLevel, ok_msg: &str, warn_msg: &str, fix_msg: &str| match lvl {
        CheckLevel::Ok => Some((ok_msg.to_owned(), ImpactLevel::Cool)),
        CheckLevel::Warn => Some((warn_msg.to_owned(), ImpactLevel::Warm)),
        CheckLevel::Fix => Some((fix_msg.to_owned(), ImpactLevel::Hot)),
        CheckLevel::Checking => Some(("SCANNING SYSTEM...".to_owned(), ImpactLevel::Neutral)),
    };

    vec![
        UiRow {
            id: RowId::SetupDriver,
            label: format!("{vendor_lbl} Driver"),
            desc_title: format!("{} GRAPHICS DRIVER", vendor_lbl.to_ascii_uppercase()),
            desc_body: format!(
                "Detected {} ({:.0} GB VRAM) with driver {}. Keeping your {} driver current ensures clean DXIL shader compilation, low latency, and stable Frame Generation.",
                hw.gpu_name, hw.vram_gb().round(), driver_val, vendor_lbl
            ),
            impact: impact_for(driver_lvl, "GPU DRIVER DETECTED", "DRIVER VERSION NOT REPORTED", "INSTALL GPU DRIVER"),
            kind: RowKind::HealthCheck {
                status: driver_lvl,
                badge: driver_lvl.badge().into(),
                value: driver_val,
                action: None,
            },
        },
        UiRow {
            id: RowId::SetupPagefile,
            label: "Windows Pagefile".into(),
            desc_title: "WINDOWS VIRTUAL MEMORY / PAGEFILE".into(),
            desc_body: if setup.pagefile_system_managed {
                format!("System managed ({} GB total commit with {} GB physical RAM). Windows grows virtual memory automatically when the game loads dense areas.", hw.commit_gb, hw.ram_gb)
            } else {
                format!("Custom/fixed pagefile detected ({} GB total commit). If you ever see out-of-memory crashes during pipeline warmup or city streaming, click SETTINGS and switch Virtual Memory to System Managed.", hw.commit_gb)
            },
            impact: impact_for(pf_lvl, "VIRTUAL MEMORY HEADROOM OK", "LOW COMMIT — SET SYSTEM MANAGED", "INCREASE PAGEFILE"),
            kind: RowKind::HealthCheck {
                status: pf_lvl,
                badge: pf_lvl.badge().into(),
                value: pf_val,
                action: (pf_lvl != CheckLevel::Ok).then(|| ("SETTINGS".into(), Action::OpenPagefileSettings)),
            },
        },
        UiRow {
            id: RowId::SetupVendorRuntime,
            label: vr_label.into(),
            desc_title: vr_title.into(),
            desc_body: vr_body,
            impact: impact_for(vr_lvl, "DRIVER & RUNTIME OPTIMIZED", "OPTIONAL IMPROVEMENT AVAILABLE", "1-CLICK FIX AVAILABLE"),
            kind: RowKind::HealthCheck {
                status: vr_lvl,
                badge: vr_lvl.badge().into(),
                value: vr_val,
                action: vr_act,
            },
        },
        UiRow {
            id: RowId::SetupHags,
            label: "GPU Scheduling (HAGS)".into(),
            desc_title: "HARDWARE-ACCELERATED GPU SCHEDULING".into(),
            desc_body: if setup.hags_enabled == Some(true) {
                if hw.vendor == GpuVendor::Nvidia {
                    "On — required for NVIDIA DLSS Frame Generation and optimal DirectX 12 presentation pacing.".into()
                } else {
                    "On — Windows Hardware-Accelerated GPU Scheduling is active for smooth DirectX 12 frame pacing.".into()
                }
            } else if hw.vendor == GpuVendor::Nvidia {
                "Off — Windows Hardware-Accelerated GPU Scheduling is required for DLSS Frame Generation. Click SETTINGS to open Windows Graphics Settings, enable it, and reboot.".into()
            } else {
                "Off — AMD FSR Frame Generation works either way, though enabling HAGS in Windows Graphics Settings can improve frame pacing on Windows 11.".into()
            },
            impact: impact_for(hags_lvl, "READY FOR FRAME GENERATION", "ENABLE IN WINDOWS FOR DLSS FG", "ENABLE HAGS"),
            kind: RowKind::HealthCheck {
                status: hags_lvl,
                badge: hags_lvl.badge().into(),
                value: hags_val,
                action: hags_act,
            },
        },
        UiRow {
            id: RowId::SetupGameFiles,
            label: "Game Files".into(),
            desc_title: "GAME DIRECTORY & ENGINE BINARY".into(),
            desc_body: if cfg.game_dir_valid() && cfg.larp_exe_valid() {
                "game_scarlett_master.exe and bin\\larp-hurricane.exe are both verified on disk. You are ready to click LAUNCH HURRICANE.".into()
            } else if !cfg.game_dir_valid() {
                "Your game folder is not linked yet. Click BROWSE and pick the folder containing game_scarlett_master.exe.".into()
            } else {
                "bin\\larp-hurricane.exe was not found next to Hurricane.exe. Keep Hurricane.exe inside the extracted Hurricane root folder.".into()
            },
            impact: impact_for(gf_lvl, "GAME & ENGINE VERIFIED", "CHECK PATHS", "SELECT GAME FOLDER"),
            kind: RowKind::HealthCheck {
                status: gf_lvl,
                badge: gf_lvl.badge().into(),
                value: gf_val,
                action: gf_act,
            },
        },
        UiRow {
            id: RowId::SetupShaders,
            label: "Shader Replacements".into(),
            desc_title: "HURRICANE SHADER REPLACEMENTS".into(),
            desc_body: if sh_lvl == CheckLevel::Ok {
                format!(
                    "Clean Hurricane replacement set ({} DXIL shaders, {} large-heap variants, decal interface {}). No stale defines or foreign shader packs detected.",
                    setup.shader_dxil_count,
                    setup.shader_heap_count,
                    if setup.shader_has_decal_interface { "present" } else { "optional" }
                )
            } else if setup.shader_defines_nonempty {
                "A non-empty bin\\shader-replace\\shader-replace.defines file was found (usually left over from a foreign shader pack) and can break Hurricane's shader replacements. Delete it or re-extract Hurricane.".into()
            } else if !setup.shader_foreign_dirs.is_empty() {
                format!("Unexpected folder(s) inside bin\\shader-replace\\: {}. Foreign shader packs can cause visual glitches or crashes.", setup.shader_foreign_dirs.join(", "))
            } else {
                "bin\\shader-replace\\ or heap-2097152\\ is incomplete. Re-extract the Hurricane update ZIP so all replacement shaders match your build.".into()
            },
            impact: impact_for(sh_lvl, "CLEAN HURRICANE SHADER SET", "CHECK FOR STALE / FOREIGN SHADERS", "RE-EXTRACT SHADERS"),
            kind: RowKind::HealthCheck {
                status: sh_lvl,
                badge: sh_lvl.badge().into(),
                value: sh_val,
                action: None,
            },
        },
        UiRow {
            id: RowId::SetupRemappers,
            label: "Controller Remappers".into(),
            desc_title: "CONTROLLER REMAPPER CONFLICT CHECK".into(),
            desc_body: if setup.remappers.is_empty() {
                if setup.steam_running {
                    "No third-party controller remappers running (DS4Windows, reWASD, etc.). Steam is running — if buttons ever feel double-mapped, disable Steam Input for Hurricane.".into()
                } else {
                    "None running. Native SDL3 controller support handles Xbox, PlayStation, and Nintendo controllers directly without extra remappers.".into()
                }
            } else {
                format!("Detected running remapper(s): {}. Third-party remappers can cause double inputs or swapped prompts because Hurricane already maps controllers natively via SDL3.", setup.remappers.join(", "))
            },
            impact: impact_for(rem_lvl, "ZERO INPUT CONFLICTS", "CLOSE REMAPPERS IF DOUBLE-INPUTS OCCUR", "CONFLICT DETECTED"),
            kind: RowKind::HealthCheck {
                status: rem_lvl,
                badge: rem_lvl.badge().into(),
                value: rem_val,
                action: None,
            },
        },
        UiRow {
            id: RowId::SetupMemoryDisk,
            label: "Memory, Disk & Runtimes".into(),
            desc_title: "SYSTEM MEMORY, FREE STORAGE & CORE DLLS".into(),
            desc_body: if setup.runtime_missing.is_empty() {
                format!(
                    "{} GB system RAM ({} GB total commit), {} GB free on the Hurricane drive, and all core runtime DLLs (D3D12 Agility SDK, SDL3, upscalers) verified on disk.",
                    hw.ram_gb, hw.commit_gb, setup.disk_free_gb
                )
            } else {
                format!(
                    "Missing core runtime file(s): {}. Extract the full Hurricane portable ZIP so bin\\D3D12, SDL3.dll, and upscaler DLLs are intact.",
                    setup.runtime_missing.join(", ")
                )
            },
            impact: impact_for(mem_lvl, "RAM, STORAGE & DLLS READY", "LOW RAM OR FREE DISK SPACE", "RESTORE MISSING DLLS"),
            kind: RowKind::HealthCheck {
                status: mem_lvl,
                badge: mem_lvl.badge().into(),
                value: mem_val,
                action: None,
            },
        },
    ]
}

/// Builds the full scrollable option list for any openable `RowKind::Picker` row.
pub fn picker_meta(id: RowId, cfg: &LauncherConfig, hw: &HardwareInfo) -> Option<PickerMeta> {
    let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;
    let opt = |label: String, sub: Option<String>, badge: Option<String>, badge_mint: bool, is_current: bool| PickerOption {
        label,
        sub,
        badge,
        badge_mint,
        is_current,
    };

    match id {
        RowId::SelectArchivedBuild => {
            if cfg.archived_builds.is_empty() {
                return None;
            }
            let options = cfg
                .archived_builds
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    let mb = b.size_bytes as f64 / (1024.0 * 1024.0);
                    opt(
                        b.label.clone(),
                        Some(format!("{mb:.1} MB")),
                        b.is_active.then(|| "ACTIVE".to_owned()),
                        true,
                        i == cfg.selected_build,
                    )
                })
                .collect();
            Some(PickerMeta {
                title: "ARCHIVED ENGINE BUILDS".into(),
                subtitle: "Select any archived engine build and click ACTIVATE BUILD (or press Enter)".into(),
                confirm_label: Some("ACTIVATE BUILD"),
                options,
                current: cfg.selected_build.min(cfg.archived_builds.len().saturating_sub(1)),
            })
        }
        RowId::SelectSaveBackup => {
            if cfg.save_backups.is_empty() {
                return None;
            }
            let options = cfg
                .save_backups
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    opt(
                        b.label.clone(),
                        Some(b.name.clone()),
                        (i == 0).then(|| "NEWEST".to_owned()),
                        true,
                        i == cfg.selected_backup,
                    )
                })
                .collect();
            Some(PickerMeta {
                title: "SAVE BACKUP SNAPSHOTS".into(),
                subtitle: "Select a snapshot and click RESTORE BACKUP (current saves are backed up first)".into(),
                confirm_label: Some("RESTORE BACKUP"),
                options,
                current: cfg.selected_backup.min(cfg.save_backups.len().saturating_sub(1)),
            })
        }
        RowId::Console => {
            let cur = usize::from(cfg.console == "series-s");
            Some(PickerMeta {
                title: "CONSOLE PROFILE".into(),
                subtitle: "Choose target Xbox console asset & memory profile".into(),
                confirm_label: None,
                options: vec![
                    opt("Xbox Series X".into(), Some("Full quality · 6236 MB stream pool".into()), Some("FULL".into()), true, cur == 0),
                    opt("Xbox Series S".into(), Some("Lower VRAM & shader load (8 GB GPUs)".into()), None, false, cur == 1),
                ],
                current: cur,
            })
        }
        RowId::HardwareProfile => {
            let cur = ProfileChoice::ALL.iter().position(|&p| p == cfg.profile).unwrap_or(0);
            let options = ProfileChoice::ALL
                .iter()
                .enumerate()
                .map(|(i, &p)| {
                    let sub = match p {
                        ProfileChoice::Auto => format!("Detects {} ({:.0} GB VRAM)", hw.vendor.label(), hw.vram_gb().round()),
                        ProfileChoice::Enthusiast => "24 GB+ VRAM · 6144 MB kept mips · 8 P-core list workers".into(),
                        ProfileChoice::Balanced => "12–16 GB VRAM · 2560 MB kept mips · balanced staging".into(),
                        ProfileChoice::LowVram => "8–10 GB VRAM · 1024 MB kept mips · tight VRAM guard".into(),
                    };
                    opt(
                        p.label(hw),
                        Some(sub),
                        (p == ProfileChoice::Auto).then(|| "AUTO".to_owned()),
                        true,
                        i == cur,
                    )
                })
                .collect();
            Some(PickerMeta {
                title: "HARDWARE TUNING PROFILE".into(),
                subtitle: "Controls kept-mip VRAM cache, deferred command-list workers, and DirectStorage staging".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::PerfOverlay => {
            let vals = [("0", "Off", "Hidden on startup (toggle live with F9)"), ("mini", "Mini HUD", "Compact 1-line FPS & frame-time strip"), ("1", "Telemetry Card", "Top-right GPU/VRAM/RAM/graph card (0 ms cost)")];
            let cur = vals.iter().position(|(k, _, _)| *k == cfg.perf_overlay).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub))| opt((*lbl).into(), Some((*sub).into()), None, false, i == cur))
                .collect();
            Some(PickerMeta {
                title: "PERFORMANCE OVERLAY (F9)".into(),
                subtitle: "Select the initial F9 overlay state on boot".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::Resolution => {
            let choices = crate::config::resolution_choices(hw);
            let native = hw.monitor_res_str();
            let cur = choices.iter().position(|r| r.eq_ignore_ascii_case(&cfg.resolution)).unwrap_or(0);
            let options = choices
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let is_nat = r.eq_ignore_ascii_case(&native);
                    let lbl = if r == "default" {
                        format!("Auto ({}×{} · Your Display)", hw.monitor_w, hw.monitor_h)
                    } else {
                        r.replace('x', " × ")
                    };
                    let badge = if is_nat {
                        Some("NATIVE".to_owned())
                    } else if r == "default" {
                        Some("AUTO".to_owned())
                    } else {
                        None
                    };
                    let sub = if is_nat {
                        Some("Matches your desktop display (Recommended)".into())
                    } else if r == "default" {
                        Some("Automatically adapts to your display (no 4K supersampling)".into())
                    } else {
                        None
                    };
                    opt(lbl, sub, badge, is_nat, i == cur)
                })
                .collect();
            Some(PickerMeta {
                title: "OUTPUT RESOLUTION".into(),
                subtitle: format!("Synced with F10 settings.ini · Your monitor is {}×{}", hw.monitor_w, hw.monitor_h),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::DisplayMode => {
            let cur = usize::from(cfg.display_mode == "windowed");
            Some(PickerMeta {
                title: "DISPLAY MODE".into(),
                subtitle: "Borderless enables Windows 11 Direct Flip & full VRR/G-SYNC/FreeSync".into(),
                confirm_label: None,
                options: vec![
                    opt("Borderless Fullscreen".into(), Some("Lowest latency · Independent Flip".into()), Some("RECOMMENDED".into()), true, cur == 0),
                    opt("Windowed".into(), Some("Resizable desktop window".into()), None, false, cur == 1),
                ],
                current: cur,
            })
        }
        RowId::FrameRate => {
            let vals = [
                ("60", "60 FPS", "Smoothest gameplay · higher GPU & CPU heat", true),
                ("40", "40 FPS", "Balanced smoothness · cooler temps & quieter fans", false),
                ("30", "30 FPS", "Console stock pace · coolest temps (ideal for laptops)", false),
            ];
            let cur = vals.iter().position(|(k, _, _, _)| *k == cfg.frame_rate).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, rec))| opt((*lbl).into(), Some((*sub).into()), rec.then(|| "RECOMMENDED".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "FRAME-RATE CAP".into(),
                subtitle: "Lower caps reduce GPU/CPU temperatures and fan noise".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::Upscaler => {
            let vals: Vec<(&str, &str, &str, bool)> = if is_nvidia {
                vec![
                    ("dlss", "NVIDIA DLSS", "RTX AI upscaling — sharpest picture & cooler GPU", true),
                    ("fsr", "AMD FSR (4 / 3.1)", "Cross-vendor upscaling fallback", false),
                    ("off", "Off (Title Scaler)", "Stock console scaler — higher GPU load", false),
                ]
            } else {
                vec![
                    ("fsr", "AMD FSR (4 / 3.1)", "Auto FSR 4 on RDNA 4 · FSR 3.1 on older GPUs", true),
                    ("off", "Off (Title Scaler)", "Stock console scaler — higher GPU load", false),
                ]
            };
            let cur = vals.iter().position(|(k, _, _, _)| k.eq_ignore_ascii_case(&cfg.upscaler)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, rec))| opt((*lbl).into(), Some((*sub).into()), rec.then(|| "RECOMMENDED".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "UPSCALER".into(),
                subtitle: "Boosts FPS and lowers GPU temperatures".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::UpscalerMode => {
            let (ew, eh) = cfg.effective_resolution_for(hw);
            let scaled = |asked: f64| -> (u32, u32) {
                let longest = f64::from(ew.max(eh).max(1));
                let r = asked.min(4096.0 / longest);
                let side = |x: u32| {
                    let lines = ((f64::from(x) * r) / 16.0 + 0.5).floor() as u32;
                    lines.min(x / 16).max(1) * 16
                };
                (side(ew), side(eh))
            };
            let vals: [(&str, &str, f64, &str, bool); 6] = [
                ("native", "Native AA", 1.0, "100% scale — max sharpness, HOTTEST GPU & highest VRAM", false),
                ("ultra quality", "Ultra Quality", 0.77, "77% scale — sharper than Quality, warmer GPU load", false),
                ("quality", "Quality", 2.0 / 3.0, "67% scale — crisp image & shadows, higher FPS & cooler GPU", true),
                ("balanced", "Balanced", 0.58, "58% scale — higher FPS (softer shadows at 1080p)", false),
                ("performance", "Performance", 0.5, "50% scale — high FPS & coolest GPU temps", false),
                ("ultra performance", "Ultra Performance", 1.0 / 3.0, "33% scale — maximum FPS for weaker GPUs", false),
            ];
            let cur = vals.iter().position(|(k, _, _, _, _)| k.eq_ignore_ascii_case(&cfg.upscaler_mode)).unwrap_or(2);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, ratio, sub, rec))| {
                    let (rw, rh) = scaled(*ratio);
                    opt(
                        format!("{lbl}  ({rw}×{rh})"),
                        Some((*sub).into()),
                        rec.then(|| "RECOMMENDED".into()),
                        true,
                        i == cur,
                    )
                })
                .collect();
            Some(PickerMeta {
                title: "UPSCALER QUALITY".into(),
                subtitle: "Lower render scale = higher FPS and cooler graphics card".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::FrameGeneration => {
            let vals: Vec<(&str, &str, &str, bool)> = if is_nvidia {
                vec![
                    ("2x", "2X Frame Generation", "Doubles visual smoothness (best balance)", true),
                    ("3x", "3X Multi-Frame Gen", "Higher smoothness · more GPU power & latency (RTX 40/50)", false),
                    ("4x", "4X Multi-Frame Gen", "Max smoothness · highest GPU power & latency (RTX 40/50)", false),
                    ("off", "Off", "Native frames only · lowest latency", false),
                ]
            } else {
                vec![
                    ("2x", "2X (AMD FSR FG)", "Doubles visual smoothness via AMD FSR FG", true),
                    ("off", "Off", "Native frames only · lowest latency", false),
                ]
            };
            let cur = vals.iter().position(|(k, _, _, _)| k.eq_ignore_ascii_case(&cfg.frame_generation)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, rec))| opt((*lbl).into(), Some((*sub).into()), rec.then(|| "RECOMMENDED".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "FRAME GENERATION".into(),
                subtitle: "Creates extra smooth frames between rendered frames".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::FgBackend => {
            let cur = usize::from(cfg.fg_backend == "ngx");
            Some(PickerMeta {
                title: "FRAME GENERATION ENGINE".into(),
                subtitle: "Choose NVIDIA Frame Generation presentation mode".into(),
                confirm_label: None,
                options: vec![
                    opt("Streamline (Newest)".into(), Some("Smoothest frame pacing (recommended)".into()), Some("RECOMMENDED".into()), true, cur == 0),
                    opt("Legacy NGX".into(), Some("Older fallback mode if needed".into()), None, false, cur == 1),
                ],
                current: cur,
            })
        }
        RowId::PedDensity | RowId::VehicleDensity => {
            let is_ped = id == RowId::PedDensity;
            let cur_str = if is_ped { &cfg.ped_density } else { &cfg.vehicle_density };
            let cur = crate::config::DENSITY_CHOICES
                .iter()
                .position(|&v| v.eq_ignore_ascii_case(cur_str))
                .unwrap_or(4);
            let options = crate::config::DENSITY_CHOICES
                .iter()
                .enumerate()
                .map(|(i, &v)| {
                    let is_def = v == "100%";
                    let sub = match v {
                        "0%" => Some("Empty streets — lowest CPU/GPU heat & max FPS".into()),
                        "25%" | "50%" => Some("Light streets — cooler CPU & smoother FPS".into()),
                        "75%" => Some("Slightly lighter — subtle FPS & thermal relief".into()),
                        "100%" => Some("Standard console density".into()),
                        "125%" => Some("Busier streets — slightly higher CPU heat".into()),
                        "150%" | "200%" => Some("Very crowded — HIGHER CPU/GPU HEAT & lower FPS".into()),
                        _ => None,
                    };
                    opt(v.to_owned(), sub, is_def.then(|| "DEFAULT".into()), true, i == cur)
                })
                .collect();
            Some(PickerMeta {
                title: if is_ped { "CROWD / NPC DENSITY".into() } else { "TRAFFIC / VEHICLE DENSITY".into() },
                subtitle: "Also adjustable live in-game via F10 · >100% raises CPU heat".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::PreloadThreads => {
            let is_amd = hw.vendor == crate::hw::GpuVendor::Amd;
            let t = hw.cpu_threads.max(2);
            let n_low = (t / 4).clamp(1, 4);
            let n_med = (t / 2).clamp(2, 8);
            let n_high = (t * 3 / 4).clamp(2, if is_amd { 8 } else { 12 });
            let n_max = t.clamp(2, if is_amd { 8 } else { 20 });
            let vals: [(&str, String, String, Option<&str>, bool); 4] = [
                (
                    "medium",
                    format!("Cool & Balanced ({n_med} threads)"),
                    "Best mix — keeps CPU temperatures safe with fast startup".into(),
                    Some("RECOMMENDED"),
                    true,
                ),
                (
                    "low",
                    format!("Quiet / Laptop ({n_low} threads)"),
                    "Coolest & quietest CPU — ideal for laptops or warm rooms".into(),
                    Some("COOLEST"),
                    true,
                ),
                (
                    "high",
                    format!("Fast · Hotter ({n_high} threads)"),
                    "Faster first-boot compile — raises CPU temps (80–90°C)".into(),
                    Some("WARMER"),
                    false,
                ),
                (
                    "max",
                    format!("Maximum · Very Hot ({n_max} threads)"),
                    if is_amd {
                        "Capped at 8 threads on AMD for driver stability".into()
                    } else {
                        "Heavy all-core load — can push CPUs to 90–100°C".into()
                    },
                    Some("HOT"),
                    false,
                ),
            ];
            let cur = vals.iter().position(|(k, _, _, _, _)| k.eq_ignore_ascii_case(&cfg.preload_threads)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, badge, mint))| {
                    opt(lbl.clone(), Some(sub.clone()), badge.map(str::to_owned), *mint, i == cur)
                })
                .collect();
            Some(PickerMeta {
                title: "STARTUP SHADER COMPILE CPU LOAD".into(),
                subtitle: "Controls CPU heat vs startup shader build speed".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::ReflexSleep => {
            let cur = usize::from(!cfg.reflex_sleep_off);
            Some(PickerMeta {
                title: "NVIDIA FRAME FEEDING".into(),
                subtitle: "Removes an unnecessary wait before each frame (+4–6 FPS)".into(),
                confirm_label: None,
                options: vec![
                    opt("Fast (Recommended)".into(), Some("Higher FPS (+4–6 base FPS) · slightly higher GPU load".into()), Some("RECOMMENDED".into()), true, cur == 0),
                    opt("Standard (Cooler)".into(), Some("Stock pacing · slightly lower GPU power draw".into()), None, false, cur == 1),
                ],
                current: cur,
            })
        }
        RowId::KeptMips => {
            let auto_mb = cfg.effective_kept_mips_mb(hw);
            let vals = [
                ("auto", format!("Auto ({auto_mb} MB)"), "Sized automatically for your GPU VRAM", true),
                ("1024", "1024 MB".into(), "Conservative — 8 GB cards", false),
                ("2048", "2048 MB".into(), "Balanced — 12 GB cards", false),
                ("4096", "4096 MB".into(), "High — 16 GB cards", false),
                ("6144", "6144 MB".into(), "Maximum — 24 GB+ cards", false),
            ];
            let cur = vals.iter().position(|(k, _, _, _)| k.eq_ignore_ascii_case(&cfg.kept_mips_override)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, rec))| opt(lbl.clone(), Some((*sub).into()), rec.then(|| "AUTO".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "KEPT MIPS VRAM CACHE".into(),
                subtitle: "VRAM pool reserved for recently streamed texture mipmaps".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::StreamBudget => {
            let vals = [
                ("default", "Default", "Uncapped console pool (6236 MB Series X)", true),
                ("2000", "2000 MB", "Strict cap for 8 GB cards", false),
                ("3000", "3000 MB", "Moderate cap for 8–10 GB cards", false),
                ("4000", "4000 MB", "High cap for 12 GB cards", false),
                ("5000", "5000 MB", "Near-full pool", false),
            ];
            let cur = vals.iter().position(|(k, _, _, _)| k.eq_ignore_ascii_case(&cfg.stream_budget)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, rec))| opt((*lbl).into(), Some((*sub).into()), rec.then(|| "DEFAULT".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "TITLE STREAM BUDGET CAP".into(),
                subtitle: "Ceiling on streamed texture & geometry pool in options.ini".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::AudioBuffer => {
            let vals = [
                ("default", "Auto (Recommended)", "43 ms high-spec · 85 ms on <=18 GiB RAM or <=12 title threads", true),
                ("low", "Low (21 ms)", "Stock console ring (lowest audio latency)", false),
                ("normal", "Normal (43 ms)", "Balanced anti-crackle buffer", false),
                ("high", "High (85 ms)", "Anti-crackle for Bluetooth / USB DACs / heavy CPU load", false),
                ("safe", "Safe (128 ms)", "Maximum headroom for heavily bottlenecked rigs", false),
            ];
            let cur = vals.iter().position(|(k, _, _, _)| k.eq_ignore_ascii_case(&cfg.audio_buffer)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, rec))| opt((*lbl).into(), Some((*sub).into()), rec.then(|| "AUTO".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "AUDIO BUFFER (ANTI-CRACKLE)".into(),
                subtitle: "Spatial audio output ring depth (takes effect at next launch)".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        _ => None,
    }
}

/// Applies an exact selection index chosen inside a pop-out picker.
/// Returns `Ok((close_modal, optional_status_msg))`.
pub fn apply_picker_index(
    id: RowId,
    idx: usize,
    cfg: &mut LauncherConfig,
    hw: &HardwareInfo,
) -> Result<(bool, Option<String>), String> {
    let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;
    match id {
        RowId::SelectArchivedBuild => {
            if idx < cfg.archived_builds.len() {
                cfg.selected_build = idx;
                let lbl = cfg.archived_builds[idx].label.clone();
                return Ok((false, Some(format!("Selected build: {lbl} — click ACTIVATE BUILD to switch"))));
            }
            return Ok((false, None));
        }
        RowId::SelectSaveBackup => {
            if idx < cfg.save_backups.len() {
                cfg.selected_backup = idx;
                let lbl = cfg.save_backups[idx].label.clone();
                return Ok((false, Some(format!("Selected snapshot: {lbl} — click RESTORE BACKUP to restore"))));
            }
            return Ok((false, None));
        }
        RowId::Console => {
            cfg.console = if idx == 1 { "series-s" } else { "series-x" }.to_owned();
        }
        RowId::HardwareProfile => {
            if let Some(&p) = ProfileChoice::ALL.get(idx) {
                cfg.profile = p;
            }
        }
        RowId::PerfOverlay => {
            if let Some(&v) = ["0", "mini", "1"].get(idx) {
                cfg.perf_overlay = v.to_owned();
            }
        }
        RowId::Resolution => {
            let choices = crate::config::resolution_choices(hw);
            if let Some(v) = choices.get(idx) {
                cfg.resolution = v.clone();
            }
        }
        RowId::DisplayMode => {
            cfg.display_mode = if idx == 1 { "windowed" } else { "borderless" }.to_owned();
        }
        RowId::FrameRate => {
            if let Some(&v) = ["60", "40", "30"].get(idx) {
                cfg.frame_rate = v.to_owned();
            }
        }
        RowId::Upscaler => {
            let list: &[&str] = if is_nvidia { &["dlss", "fsr", "off"] } else { &["fsr", "off"] };
            if let Some(&v) = list.get(idx) {
                cfg.upscaler = v.to_owned();
            }
        }
        RowId::UpscalerMode => {
            if let Some(&v) = ["native", "ultra quality", "quality", "balanced", "performance", "ultra performance"].get(idx) {
                cfg.upscaler_mode = v.to_owned();
            }
        }
        RowId::FrameGeneration => {
            let list: &[&str] = if is_nvidia { &["2x", "3x", "4x", "off"] } else { &["2x", "off"] };
            if let Some(&v) = list.get(idx) {
                cfg.frame_generation = v.to_owned();
            }
        }
        RowId::FgBackend => {
            cfg.fg_backend = if idx == 1 { "ngx" } else { "streamline" }.to_owned();
        }
        RowId::PedDensity => {
            if let Some(&v) = crate::config::DENSITY_CHOICES.get(idx) {
                cfg.ped_density = v.to_owned();
            }
        }
        RowId::VehicleDensity => {
            if let Some(&v) = crate::config::DENSITY_CHOICES.get(idx) {
                cfg.vehicle_density = v.to_owned();
            }
        }
        RowId::PreloadThreads => {
            if let Some(&v) = ["medium", "low", "high", "max"].get(idx) {
                cfg.preload_threads = v.to_owned();
            }
        }
        RowId::ReflexSleep => {
            cfg.reflex_sleep_off = idx == 0;
        }
        RowId::KeptMips => {
            if let Some(&v) = ["auto", "1024", "2048", "4096", "6144"].get(idx) {
                cfg.kept_mips_override = v.to_owned();
            }
        }
        RowId::StreamBudget => {
            if let Some(&v) = ["default", "2000", "3000", "4000", "5000"].get(idx) {
                cfg.stream_budget = v.to_owned();
            }
        }
        RowId::AudioBuffer => {
            if let Some(&v) = ["default", "low", "normal", "high", "safe"].get(idx) {
                cfg.audio_buffer = v.to_owned();
            }
        }
        _ => return Ok((true, None)),
    }
    cfg.save_all()?;
    Ok((true, Some("Settings saved".to_owned())))
}

pub fn apply_row_action(tab: Tab, row: usize, delta: i32, cfg: &mut LauncherConfig, hw: &HardwareInfo) -> Result<Option<String>, String> {
    let rows = rows_for_tab(tab, cfg, hw);
    let Some(item) = rows.get(row) else {
        return Ok(None);
    };
    let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;
    let dir = if delta < 0 { -1isize } else { 1isize };
    match item.id {
        RowId::GameDir
        | RowId::SnatchSavesAuto
        | RowId::ImportSavesFolder
        | RowId::GitHubUpdate
        | RowId::ImportBuild
        | RowId::ApplyArchivedBuild
        | RowId::BackupSaves
        | RowId::RestoreBackup
        | RowId::ExportSaves
        | RowId::ClearCache
        | RowId::EmptyMods
        | RowId::CreditHurricane
        | RowId::CreditFoundations
        | RowId::CreditCoreGpu
        | RowId::CreditAmdLinux
        | RowId::CreditInputUi
        | RowId::CreditTesters
        | RowId::CreditRepoLink
        | RowId::CreditUpstreamLink
        | RowId::SetupDriver
        | RowId::SetupPagefile
        | RowId::SetupVendorRuntime
        | RowId::SetupHags
        | RowId::SetupGameFiles
        | RowId::SetupShaders
        | RowId::SetupRemappers
        | RowId::SetupMemoryDisk => return Ok(None),
        RowId::SelectArchivedBuild => {
            if !cfg.archived_builds.is_empty() {
                let n = cfg.archived_builds.len() as isize;
                cfg.selected_build = (cfg.selected_build as isize + dir).rem_euclid(n) as usize;
            }
            return Ok(None);
        }
        RowId::SelectSaveBackup => {
            if !cfg.save_backups.is_empty() {
                let n = cfg.save_backups.len() as isize;
                cfg.selected_backup = (cfg.selected_backup as isize + dir).rem_euclid(n) as usize;
            }
            return Ok(None);
        }
        RowId::Console => {
            cfg.console = cycle_str(&cfg.console, &["series-x", "series-s"], dir);
        }
        RowId::HardwareProfile => {
            let idx = ProfileChoice::ALL.iter().position(|&p| p == cfg.profile).unwrap_or(0);
            let next = (idx as isize + dir).rem_euclid(ProfileChoice::ALL.len() as isize) as usize;
            cfg.profile = ProfileChoice::ALL[next];
        }
        RowId::SkipIntro => cfg.skip_intro = !cfg.skip_intro,
        RowId::AdvancedInfo => cfg.advanced_info = !cfg.advanced_info,
        RowId::CaptureMode => cfg.capture_mode = !cfg.capture_mode,
        RowId::KeyboardDriving => cfg.keyboard_driving = !cfg.keyboard_driving,
        RowId::SmoothSteering => cfg.smooth_steering = !cfg.smooth_steering,
        RowId::FlightMouse => cfg.flight_mouse = !cfg.flight_mouse,
        RowId::PerfOverlay => {
            cfg.perf_overlay = cycle_str(&cfg.perf_overlay, &["0", "mini", "1"], dir);
        }
        RowId::Resolution => {
            let choices = crate::config::resolution_choices(hw);
            let refs: Vec<&str> = choices.iter().map(String::as_str).collect();
            cfg.resolution = cycle_str(&cfg.resolution, &refs, dir);
        }
        RowId::DisplayMode => {
            cfg.display_mode = cycle_str(&cfg.display_mode, &["borderless", "windowed"], dir);
        }
        RowId::FrameRate => {
            cfg.frame_rate = cycle_str(&cfg.frame_rate, &["60", "40", "30"], dir);
        }
        RowId::Upscaler => {
            let list: &[&str] = if is_nvidia { &["dlss", "fsr", "off"] } else { &["fsr", "off"] };
            cfg.upscaler = cycle_str(&cfg.upscaler, list, dir);
        }
        RowId::UpscalerMode => {
            cfg.upscaler_mode = cycle_str(
                &cfg.upscaler_mode,
                &["native", "ultra quality", "quality", "balanced", "performance", "ultra performance"],
                dir,
            );
        }
        RowId::FrameGeneration => {
            let list: &[&str] = if is_nvidia { &["2x", "3x", "4x", "off"] } else { &["2x", "off"] };
            cfg.frame_generation = cycle_str(&cfg.frame_generation, list, dir);
        }
        RowId::FgBackend => {
            cfg.fg_backend = cycle_str(&cfg.fg_backend, &["streamline", "ngx"], dir);
        }
        RowId::MfgUnlocker => cfg.mfg_unlocker = !cfg.mfg_unlocker,
        RowId::RayReconstruction => cfg.ray_reconstruction = !cfg.ray_reconstruction,
        RowId::DepthOfField => cfg.depth_of_field = !cfg.depth_of_field,
        RowId::Hdr => cfg.hdr = !cfg.hdr,
        RowId::PedDensity => {
            cfg.ped_density = cycle_str(&cfg.ped_density, crate::config::DENSITY_CHOICES, dir);
        }
        RowId::VehicleDensity => {
            cfg.vehicle_density = cycle_str(&cfg.vehicle_density, crate::config::DENSITY_CHOICES, dir);
        }
        RowId::ResetConsoleDefaults => return Ok(None),
        RowId::PreloadThreads => {
            cfg.preload_threads = cycle_str(&cfg.preload_threads, &["medium", "low", "high", "max"], dir);
        }
        RowId::ReflexSleep => cfg.reflex_sleep_off = !cfg.reflex_sleep_off,
        RowId::AntiLag2 => cfg.amd_anti_lag2 = !cfg.amd_anti_lag2,
        RowId::FeedDirect => cfg.feed_direct = !cfg.feed_direct,
        RowId::ShaderSuite => cfg.shader_suite = !cfg.shader_suite,
        RowId::AsyncCompute => cfg.async_compute_mode = !cfg.async_compute_mode,
        RowId::KeptMips => {
            cfg.kept_mips_override = cycle_str(&cfg.kept_mips_override, &["auto", "1024", "2048", "4096", "6144"], dir);
        }
        RowId::StreamBudget => {
            cfg.stream_budget = cycle_str(&cfg.stream_budget, &["default", "2000", "3000", "4000", "5000"], dir);
        }
        RowId::AudioBuffer => {
            cfg.audio_buffer = cycle_str(&cfg.audio_buffer, &["default", "low", "normal", "high", "safe"], dir);
        }
        RowId::AudioForceStereo => cfg.audio_force_stereo = !cfg.audio_force_stereo,
        RowId::DiagnosticsMode => cfg.diagnostics_mode = !cfg.diagnostics_mode,
        RowId::PgoGenMode => cfg.pgo_gen_mode = !cfg.pgo_gen_mode,
        RowId::ModItem(idx) => {
            let msg = cfg.toggle_mod(idx)?;
            return Ok(Some(msg));
        }
    }
    cfg.save_all()?;
    Ok(Some("Settings saved".to_owned()))
}

fn cycle_str(cur: &str, list: &[&str], dir: isize) -> String {
    let idx = list.iter().position(|&v| v.eq_ignore_ascii_case(cur)).unwrap_or(0);
    let next = (idx as isize + dir).rem_euclid(list.len() as isize) as usize;
    list[next].to_owned()
}

fn title_case(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            let mut cs = w.chars();
            match cs.next() {
                Some(c) => c.to_uppercase().collect::<String>() + cs.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ============================================================================
// Pure-Rust GDI 32-bit DIB Canvas with Exact GetTextMetricsW Centering
// ============================================================================

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[repr(C)]
struct TextMetricW {
    tm_height: i32,
    tm_ascent: i32,
    tm_descent: i32,
    tm_internal_leading: i32,
    tm_external_leading: i32,
    tm_ave_char_width: i32,
    tm_max_char_width: i32,
    tm_weight: i32,
    tm_overhang: i32,
    tm_digitized_aspect_x: i32,
    tm_digitized_aspect_y: i32,
    tm_first_char: u16,
    tm_last_char: u16,
    tm_default_char: u16,
    tm_break_char: u16,
    tm_italic: u8,
    tm_underlined: u8,
    tm_struck_out: u8,
    tm_pitch_and_family: u8,
    tm_char_set: u8,
    _pad: [u8; 3],
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GetTextMetricsW(hdc: *mut c_void, tm: *mut TextMetricW) -> i32;
    fn GdiFlush() -> i32;
    fn BitBlt(
        dest: *mut c_void,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        src: *mut c_void,
        x1: i32,
        y1: i32,
        rop: u32,
    ) -> i32;
}

const TRANSPARENT: i32 = 1;
const CLEARTYPE_QUALITY: u32 = 5;
const DEFAULT_CHARSET: u32 = 1;
const SRCCOPY: u32 = 0x00CC_0020;

type Font = (&'static str, u32, i32);

pub struct Canvas {
    dc: *mut c_void,
    bitmap: *mut c_void,
    old: *mut c_void,
    bits: *mut u8,
    pub w: i32,
    pub h: i32,
    fonts: HashMap<Font, *mut c_void>,
    metrics: HashMap<Font, (i32, i32)>,
    cached_bg: Vec<u8>,
    pub update_popup_max_scroll: usize,
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Option<Self> {
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            let mut c = Self {
                dc,
                bitmap,
                old,
                bits: bits.cast(),
                w: w as i32,
                h: h as i32,
                fonts: HashMap::new(),
                metrics: HashMap::new(),
                cached_bg: Vec::new(),
                update_popup_max_scroll: 0,
            };
            c.bake_background();
            Some(c)
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.w as u32, self.h as u32)
    }

    pub fn blit_to(&self, target_dc: *mut c_void) {
        unsafe {
            GdiFlush();
            BitBlt(target_dc, 0, 0, self.w, self.h, self.dc, 0, 0, SRCCOPY);
        }
    }

    fn px(&mut self) -> &mut [u8] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    fn font(&mut self, font: Font) -> *mut c_void {
        let (face, px, weight) = font;
        *self.fonts.entry(font).or_insert_with(|| {
            let name: Vec<u16> = face.encode_utf16().chain([0]).collect();
            unsafe {
                CreateFontW(-(px as i32), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, name.as_ptr())
            }
        })
    }

    fn cap_center_offset(&mut self, font: Font) -> f32 {
        if let Some(&(ascent, lead)) = self.metrics.get(&font) {
            return (ascent + lead) as f32 * 0.5;
        }
        let f = self.font(font);
        let mut tm: TextMetricW = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            SelectObject(self.dc, f);
            GetTextMetricsW(self.dc, &mut tm) != 0
        };
        let (ascent, lead) = if ok && tm.tm_ascent > 0 {
            (tm.tm_ascent, tm.tm_internal_leading)
        } else {
            ((font.1 as f32 * 1.18).round() as i32, (font.1 as f32 * 0.14).round() as i32)
        };
        self.metrics.insert(font, (ascent, lead));
        (ascent + lead) as f32 * 0.5
    }

    fn width(&mut self, text: &str, font: Font) -> f32 {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = GdiSize { cx: 0, cy: 0 };
        unsafe {
            SelectObject(self.dc, f);
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut size);
        }
        size.cx as f32
    }

    fn text(&mut self, x: f32, mid: f32, text: &str, font: Font, (r, g, b): Rgb) {
        if text.is_empty() {
            return;
        }
        let top = mid - self.cap_center_offset(font);
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            SelectObject(self.dc, f);
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            TextOutW(self.dc, x.round() as i32, top.round() as i32, wide.as_ptr(), wide.len() as i32);
        }
    }

    fn text_right(&mut self, right: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        let w = self.width(text, font);
        self.text(right - w, mid, text, font, rgb);
    }

    fn text_center(&mut self, cx: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        let w = self.width(text, font);
        self.text(cx - w * 0.5, mid, text, font, rgb);
    }

    fn fitted(&mut self, text: &str, font: Font, room: f32) -> String {
        if room <= 8.0 {
            return String::new();
        }
        if self.width(text, font) <= room {
            return text.to_owned();
        }
        let chars: Vec<char> = text.chars().collect();
        for n in (0..chars.len()).rev() {
            let cut = chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
            if self.width(&cut, font) <= room {
                return cut;
            }
        }
        String::new()
    }

    fn wrap(&mut self, text: &str, font: Font, room: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        for word in text.split_whitespace() {
            let next = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if !line.is_empty() && self.width(&next, font) > room {
                lines.push(line);
                line = word.to_owned();
            } else {
                line = next;
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        lines
    }

    fn fill(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32) {
        let (w, h) = (self.w, self.h);
        let ix0 = (x0.round() as i32).max(0);
        let iy0 = (y0.round() as i32).max(0);
        let ix1 = (x1.round() as i32).min(w);
        let iy1 = (y1.round() as i32).min(h);
        if ix0 >= ix1 || iy0 >= iy1 {
            return;
        }
        let px = self.px();
        for y in iy0..iy1 {
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                blend_px(&mut px[(row + x as usize) * 4..], rgb, a);
            }
        }
    }

    fn stroke_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, t: f32, rgb: Rgb, a: f32) {
        self.fill(x0, y0, x1, y0 + t, rgb, a);
        self.fill(x0, y1 - t, x1, y1, rgb, a);
        self.fill(x0, y0 + t, x0 + t, y1 - t, rgb, a);
        self.fill(x1 - t, y0 + t, x1, y1 - t, rgb, a);
    }

    fn fill_grad_h(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, left: (Rgb, f32), right: (Rgb, f32)) {
        let (w, h) = (self.w, self.h);
        let ix0 = (x0.round() as i32).max(0);
        let iy0 = (y0.round() as i32).max(0);
        let ix1 = (x1.round() as i32).min(w);
        let iy1 = (y1.round() as i32).min(h);
        if ix0 >= ix1 || iy0 >= iy1 {
            return;
        }
        let span = (x1 - x0).max(1.0);
        let px = self.px();
        for y in iy0..iy1 {
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
                let rgb = lerp_rgb(left.0, right.0, t);
                let a = left.1 + (right.1 - left.1) * t;
                if a > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a);
                }
            }
        }
    }

    fn fill_grad_y(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, top: Rgb, bot: Rgb, a: f32) {
        let (w, h) = (self.w, self.h);
        let ix0 = (x0.round() as i32).max(0);
        let iy0 = (y0.round() as i32).max(0);
        let ix1 = (x1.round() as i32).min(w);
        let iy1 = (y1.round() as i32).min(h);
        if ix0 >= ix1 || iy0 >= iy1 {
            return;
        }
        let span = (y1 - y0).max(1.0);
        let px = self.px();
        for y in iy0..iy1 {
            let t = ((y as f32 + 0.5 - y0) / span).clamp(0.0, 1.0);
            let rgb = lerp_rgb(top, bot, t);
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                blend_px(&mut px[(row + x as usize) * 4..], rgb, a);
            }
        }
    }

    fn rounded_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, rgb: Rgb, a: f32) {
        let (w, h) = (self.w, self.h);
        let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);
        let ix0 = (x0.floor() as i32 - 1).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = (x1.ceil() as i32 + 1).min(w);
        let iy1 = (y1.ceil() as i32 + 1).min(h);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let pxc = x as f32 + 0.5;
                let qx = (pxc - cx).abs() - hx;
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    fn rounded_rect_grad_h(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, left: Rgb, right: Rgb, a: f32) {
        let (w, h) = (self.w, self.h);
        let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);
        let span = (x1 - x0).max(1.0);
        let ix0 = (x0.floor() as i32 - 1).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = (x1.ceil() as i32 + 1).min(w);
        let iy1 = (y1.ceil() as i32 + 1).min(h);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let pxc = x as f32 + 0.5;
                let qx = (pxc - cx).abs() - hx;
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    let t = ((pxc - x0) / span).clamp(0.0, 1.0);
                    let rgb = lerp_rgb(left, right, t);
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    fn rounded_outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, t: f32, rgb: Rgb, a: f32) {
        let (w, h) = (self.w, self.h);
        let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);
        let ix0 = (x0.floor() as i32 - 1).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = (x1.ceil() as i32 + 1).min(w);
        let iy1 = (y1.ceil() as i32 + 1).min(h);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let pxc = x as f32 + 0.5;
                let qx = (pxc - cx).abs() - hx;
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                let cov = (0.5 - d).clamp(0.0, 1.0).min((d + t + 0.5).clamp(0.0, 1.0));
                if cov > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    fn round_pill(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32) {
        let r = (y1 - y0) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let lx = x0 + r;
        let rx = (x1 - r).max(lx);
        let (w, h) = (self.w, self.h);
        let ix0 = (x0.floor() as i32 - 1).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = (x1.ceil() as i32 + 1).min(w);
        let iy1 = (y1.ceil() as i32 + 1).min(h);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let pxc = x as f32 + 0.5;
                let cx = pxc.clamp(lx, rx);
                let d = ((pxc - cx).powi(2) + (py - cy).powi(2)).sqrt() - r;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, rgb: Rgb, a: f32) {
        self.round_pill(cx - r, cy - r, cx + r, cy + r, rgb, a);
    }

    fn chevron(&mut self, cx: f32, cy: f32, size: f32, dir: f32, rgb: Rgb, a: f32) {
        let half = size * 0.5;
        let tip = (cx + dir * size * 0.34, cy);
        let top = (cx - dir * size * 0.24, cy - half);
        let bot = (cx - dir * size * 0.24, cy + half);
        self.aa_seg(top, tip, (size * 0.14).max(1.0), rgb, a);
        self.aa_seg(bot, tip, (size * 0.14).max(1.0), rgb, a);
    }

    fn chevron_v(&mut self, cx: f32, cy: f32, size: f32, dir: f32, rgb: Rgb, a: f32) {
        let half = size * 0.5;
        let tip = (cx, cy + dir * size * 0.32);
        let left = (cx - half, cy - dir * size * 0.22);
        let right = (cx + half, cy - dir * size * 0.22);
        self.aa_seg(left, tip, (size * 0.14).max(1.0), rgb, a);
        self.aa_seg(right, tip, (size * 0.14).max(1.0), rgb, a);
    }

    fn aa_seg(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), r: f32, rgb: Rgb, a: f32) {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let pad = r + 1.2;
        let (w, h) = (self.w, self.h);
        let ix0 = ((ax.min(bx) - pad).floor() as i32).max(0);
        let iy0 = ((ay.min(by) - pad).floor() as i32).max(0);
        let ix1 = ((ax.max(bx) + pad).ceil() as i32).min(w);
        let iy1 = ((ay.max(by) + pad).ceil() as i32).min(h);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let pxc = x as f32 + 0.5;
                let s = (((pxc - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
                let d = ((pxc - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    fn bake_background(&mut self) {
        let (w, h) = (self.w as usize, self.h as usize);
        let fw = (w as f32 - 1.0).max(1.0);
        let fh = (h as f32 - 1.0).max(1.0);
        let px = self.px();
        for y in 0..h {
            let ty = y as f32 / fh;
            let left = lerp_rgb(BG_TL, BG_BL, ty);
            let right = lerp_rgb(BG_TR, BG_BR, ty);
            let row = y * w;
            for x in 0..w {
                let tx = x as f32 / fw;
                let (r, g, b) = lerp_rgb(left, right, tx);
                let i = (row + x) * 4;
                px[i] = b;
                px[i + 1] = g;
                px[i + 2] = r;
                px[i + 3] = 255;
            }
        }
        // Subtle atmospheric tropical palm silhouettes in bottom-right (matching F10 Studio backdrop).
        let k = (self.w as f32 / BASE_W as f32).min(self.h as f32 / BASE_H as f32);
        let ox = (self.w as f32 * 0.44).floor();
        let oy = (self.h as f32 * 0.40).floor();
        let mw = (self.w as f32 - ox).max(1.0) as usize;
        let mh = (self.h as f32 - oy).max(1.0) as usize;

        let mut far = vec![0u8; mw * mh];
        stamp_palm(&mut far, mw, mh, ox, oy, k, (685.0, 718.0), (664.0, 600.0), (632.0, 528.0), 8.5, 4.8, 98.0, 1.2);
        stamp_palm(&mut far, mw, mh, ox, oy, k, (924.0, 718.0), (936.0, 578.0), (956.0, 500.0), 9.0, 5.0, 104.0, 2.7);
        self.apply_mask(&far, mw, mh, ox as i32, oy as i32, PALM_DARK, 0.16);

        let mut hero = vec![0u8; mw * mh];
        stamp_palm(&mut hero, mw, mh, ox, oy, k, (842.0, 720.0), (832.0, 542.0), (822.0, 428.0), 13.0, 7.0, 144.0, 0.4);
        stamp_palm(&mut hero, mw, mh, ox, oy, k, (1076.0, 720.0), (1065.0, 566.0), (1048.0, 474.0), 12.0, 6.4, 130.0, 3.8);
        self.apply_mask(&hero, mw, mh, ox as i32, oy as i32, PALM_DARK, 0.34);

        self.cached_bg = self.px().to_vec();
    }

    fn apply_mask(&mut self, mask: &[u8], mw: usize, mh: usize, ox: i32, oy: i32, rgb: Rgb, alpha: f32) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in 0..mh {
            let dy = oy + y as i32;
            if dy < 0 || dy >= h {
                continue;
            }
            let drow = (dy * w) as usize;
            let mrow = y * mw;
            for x in 0..mw {
                let cov = mask[mrow + x];
                if cov == 0 {
                    continue;
                }
                let dx = ox + x as i32;
                if dx < 0 || dx >= w {
                    continue;
                }
                blend_px(&mut px[(drow + dx as usize) * 4..], rgb, alpha * (cov as f32 / 255.0));
            }
        }
    }

    pub fn paint(&mut self, cfg: &LauncherConfig, hw: &HardwareInfo, ui: &UiState) -> Vec<HitRect> {
        let mut hits = Vec::with_capacity(64);
        let bg = self.cached_bg.clone();
        self.px().copy_from_slice(&bg);

        let k = (self.w as f32 / BASE_W as f32).min(self.h as f32 / BASE_H as f32);
        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let margin = s(28.0);
        let modal_open = ui.picker.is_some()
            || (ui.update_popup_open && matches!(ui.update_state, crate::updater::UpdateState::Available(_)));

        // ============================================== 1. Unified Studio Obsidian Header + Tab Rail
        let top_bar_h = s(52.0);
        let tab_strip_h = s(42.0);
        let chrome_bot = top_bar_h + tab_strip_h;
        self.fill_grad_y(0.0, 0.0, fw, chrome_bot, BAR_TOP, BAR_BOT, 0.97);
        // Signature 3px Hurricane coral-pink neon top accent stripe (exact match with F10 Studio).
        self.fill(0.0, 0.0, fw, s(3.0).max(2.0), PINK, 1.0);
        self.fill(0.0, chrome_bot - one, fw, chrome_bot, WHITE, 0.14);

        let head_mid = s(3.0) + (top_bar_h - s(3.0)) * 0.5;
        let title_font = (HEAD_FACE, px(28.0), 700);
        let sub_title_font = (HEAD_FACE, px(20.5), 400);
        self.text(margin, head_mid, "HURRICANE", title_font, WHITE);
        let title_w = self.width("HURRICANE", title_font);

        // Coral-pink vertical separator + LAUNCHER subtitle (identical to HURRICANE | SETTINGS).
        let sep_x = margin + title_w + s(11.0);
        self.fill(sep_x, head_mid - s(9.5), sep_x + s(2.4).max(2.0), head_mid + s(9.5), PINK, 0.96);
        let sub_x = sep_x + s(11.0);
        self.text(sub_x, head_mid + s(0.5), "LAUNCHER", sub_title_font, LILAC);
        let sub_w = self.width("LAUNCHER", sub_title_font);

        // Sleek dark-glass version pill badge with coral glowing dot.
        let badge_txt = BUILD_TAG.to_ascii_uppercase();
        let badge_font = (HEAD_FACE, px(12.5), 700);
        let badge_tw = self.width(&badge_txt, badge_font);
        let pill_h = s(23.0);
        let pill_r = s(4.5);
        let bx0 = sub_x + sub_w + s(14.0);
        let bx1 = bx0 + badge_tw + s(28.0);
        let by0 = head_mid - pill_h * 0.5;
        self.rounded_rect(bx0, by0, bx1, by0 + pill_h, pill_r, PILL_BG, 0.96);
        self.rounded_outline(bx0, by0, bx1, by0 + pill_h, pill_r, one, PINK, 0.42);
        self.circle(bx0 + s(10.5), head_mid, s(3.0), PINK, 0.98);
        self.text(bx0 + s(18.5), head_mid, &badge_txt, badge_font, BODY_TEXT);

        // Always-visible clickable UPDATES pill right beside the version badge so anyone can
        // immediately spot and open 1-click updates from any tab.
        let (upd_txt, upd_bg, upd_rim, upd_dot, upd_fg, upd_rim_a) = match ui.update_state {
            crate::updater::UpdateState::Available(ref rel) => (
                format!("UPDATE READY: {}", rel.tag.to_ascii_uppercase()),
                MINT_BG,
                MINT,
                MINT,
                MINT,
                0.68,
            ),
            crate::updater::UpdateState::Downloading(_) => (
                "UPDATING...".to_owned(),
                AMBER_BG,
                AMBER,
                AMBER,
                AMBER,
                0.68,
            ),
            crate::updater::UpdateState::Checking => (
                "CHECKING UPDATES...".to_owned(),
                PILL_BG,
                LILAC,
                LILAC,
                LILAC,
                0.38,
            ),
            crate::updater::UpdateState::UpToDate(_) | crate::updater::UpdateState::Installed(_) => (
                "UPDATES".to_owned(),
                PILL_BG,
                MINT,
                MINT,
                BODY_TEXT,
                0.45,
            ),
            crate::updater::UpdateState::Error(_) => (
                "UPDATES".to_owned(),
                WARN_BG,
                AMBER,
                AMBER,
                AMBER,
                0.55,
            ),
            crate::updater::UpdateState::Idle => (
                "UPDATES".to_owned(),
                PILL_BG,
                PINK,
                PINK,
                BODY_TEXT,
                0.42,
            ),
        };
        let upd_tw = self.width(&upd_txt, badge_font);
        let ux0 = bx1 + s(8.0);
        let ux1 = ux0 + upd_tw + s(28.0);
        let upd_hover = !modal_open && ui.hover_action == Some(Action::OpenUpdateTab);
        self.rounded_rect(ux0, by0, ux1, by0 + pill_h, pill_r, if upd_hover { TAB_ACTIVE } else { upd_bg }, if upd_hover { 1.0 } else { 0.94 });
        self.rounded_outline(ux0, by0, ux1, by0 + pill_h, pill_r, one, upd_rim, if upd_hover { 0.95 } else { upd_rim_a });
        self.circle(ux0 + s(10.5), head_mid, s(3.0), upd_dot, 0.98);
        self.text(ux0 + s(18.5), head_mid, &upd_txt, badge_font, if upd_hover { WHITE } else { upd_fg });
        if !modal_open {
            hits.push(HitRect {
                x0: ux0,
                y0: by0 - s(2.0),
                x1: ux1,
                y1: by0 + pill_h + s(2.0),
                action: Action::OpenUpdateTab,
                row_idx: None,
            });
        }
        let left_end = ux1;

        // Right-aligned dark-glass vendor/heap pill + width-budgeted hardware readout.
        let heap_txt = ui.heap_status.pill_text(hw.vendor);
        let pill_font = (HEAD_FACE, px(12.5), 700);
        let heap_tw = self.width(&heap_txt, pill_font);
        let heap_w = heap_tw + s(28.0);
        let heap_x1 = fw - margin;
        let heap_x0 = heap_x1 - heap_w;
        let heap_hov = !modal_open && ui.hover_action == Some(Action::FixNvidiaHeap);
        let (heap_bg, heap_rim, heap_dot, heap_fg, heap_clickable) = match ui.heap_status {
            HeapStatus::Ok(_) => (MINT_BG, MINT, MINT, MINT, false),
            HeapStatus::Low(_) => (WARN_BG, PINK, PINK, if heap_hov { WHITE } else { PINK_LIGHT }, true),
            _ => (PILL_BG, WHITE, LILAC, BODY_TEXT, false),
        };
        let heap_rim_a = match ui.heap_status {
            HeapStatus::Ok(_) => 0.55,
            HeapStatus::Low(_) => if heap_hov { 0.95 } else { 0.65 },
            _ => 0.22,
        };
        self.rounded_rect(heap_x0, by0, heap_x1, by0 + pill_h, pill_r, heap_bg, 0.96);
        self.rounded_outline(heap_x0, by0, heap_x1, by0 + pill_h, pill_r, one, heap_rim, heap_rim_a);
        self.circle(heap_x0 + s(10.5), head_mid, s(3.0), heap_dot, 0.98);
        self.text(heap_x0 + s(18.5), head_mid, &heap_txt, pill_font, heap_fg);
        if heap_clickable && !modal_open {
            hits.push(HitRect {
                x0: heap_x0,
                y0: by0 - s(2.0),
                x1: heap_x1,
                y1: by0 + pill_h + s(2.0),
                action: Action::FixNvidiaHeap,
                row_idx: None,
            });
        }

        let hw_font = (BODY_FACE, px(12.0), 400);
        let hw_room = (heap_x0 - s(16.0) - (left_end + s(16.0))).max(s(80.0));
        let hw_fit = self.fitted(&hw.summary_chip(), hw_font, hw_room);
        self.text_right(heap_x0 - s(14.0), head_mid, &hw_fit, hw_font, LILAC);

        // Delicate hairline separating title row from the integrated Studio tab strip.
        self.fill(margin, top_bar_h, fw - margin, top_bar_h + one, WHITE, 0.08);

        // ================================================== 2. Integrated Studio Tab Strip
        let tab_y0 = top_bar_h + s(6.0);
        let tab_h = s(30.0);
        let tab_y1 = tab_y0 + tab_h;
        let tab_mid = (tab_y0 + tab_y1) * 0.5;
        let tab_font = (HEAD_FACE, px(15.5), 700);
        let content_w = (fw - 2.0 * margin).max(s(640.0));
        let tab_gap = s(6.0);
        let tab_w = (content_w - tab_gap * (Tab::ALL.len() as f32 - 1.0)) / Tab::ALL.len() as f32;

        for (idx, tab) in Tab::ALL.iter().copied().enumerate() {
            let tx0 = margin + idx as f32 * (tab_w + tab_gap);
            let tx1 = tx0 + tab_w;
            let active = ui.tab == tab;
            let hovered = !modal_open && ui.hover_action == Some(Action::SelectTab(tab));
            if active {
                self.rounded_rect(tx0, tab_y0, tx1, tab_y1, s(4.5), TAB_ACTIVE, 0.98);
                self.rounded_outline(tx0, tab_y0, tx1, tab_y1, s(4.5), one, PINK, 0.40);
                // Signature coral-pink bottom indicator line matching F10 Studio tabs.
                self.fill(tx0 + s(3.0), tab_y1 - s(2.8).max(2.0), tx1 - s(3.0), tab_y1, PINK, 1.0);
            } else if hovered {
                self.rounded_rect(tx0, tab_y0, tx1, tab_y1, s(4.5), TAB_HOVER, 0.90);
                self.rounded_outline(tx0, tab_y0, tx1, tab_y1, s(4.5), one, WHITE, 0.18);
            } else if idx + 1 < Tab::ALL.len() && Tab::ALL[idx + 1] != ui.tab {
                let sep = tx1 + tab_gap * 0.5;
                self.fill(sep, tab_mid - s(7.0), sep + one, tab_mid + s(7.0), WHITE, 0.09);
            }
            let fg_col = if active || hovered { WHITE } else { LILAC };
            if tab == Tab::Setup {
                let (setup_lvl, _, _) = ui.setup_report.overall_summary(cfg, hw, ui.heap_status);
                let dot_col = match setup_lvl {
                    crate::setup::CheckLevel::Ok => MINT,
                    crate::setup::CheckLevel::Warn => AMBER,
                    crate::setup::CheckLevel::Fix => WARN_RED,
                    crate::setup::CheckLevel::Checking => LILAC,
                };
                let tw = self.width(tab.label(), tab_font);
                let total_w = tw + s(11.0);
                let start_x = (tx0 + tx1 - total_w) * 0.5;
                self.circle(start_x + s(3.2), tab_mid, s(3.0), dot_col, 0.98);
                self.text(start_x + s(10.5), tab_mid, tab.label(), tab_font, fg_col);
            } else {
                self.text_center((tx0 + tx1) * 0.5, tab_mid, tab.label(), tab_font, fg_col);
            }
            if !modal_open {
                hits.push(HitRect {
                    x0: tx0,
                    y0: tab_y0,
                    x1: tx1,
                    y1: tab_y1,
                    action: Action::SelectTab(tab),
                    row_idx: None,
                });
            }
        }

        // ============================================== 3. Two-Column Framed Obsidian Cards
        let body_y0 = chrome_bot + s(12.0);
        let foot_h = s(58.0);
        let foot_y0 = fh - foot_h;
        let body_y1 = foot_y0 - s(12.0);
        let gutter = s(14.0);

        let left_x0 = margin;
        let left_w = ((content_w - gutter) * 0.575).max(s(420.0));
        let left_x1 = left_x0 + left_w;
        let right_x0 = left_x1 + gutter;
        let right_x1 = fw - margin;
        let right_w = (right_x1 - right_x0).max(s(240.0));

        // Left Obsidian Glass Card (`CARD_TOP -> CARD_BOT`, crisp 1px white@13% rim + subtle top specular).
        let list_hdr_h = s(34.0);
        self.fill_grad_y(left_x0, body_y0, left_x1, body_y1, CARD_TOP, CARD_BOT, 0.95);
        self.stroke_rect(left_x0, body_y0, left_x1, body_y1, one, WHITE, 0.13);
        self.fill(left_x0 + one, body_y0 + one, left_x1 - one, body_y0 + s(2.5), WHITE, 0.05);

        let sec_font = (HEAD_FACE, px(15.0), 700);
        let sec_title = match ui.tab {
            Tab::Play => "LAUNCH CONFIGURATION",
            Tab::Setup => "PC SETUP & SYSTEM HEALTH CHECKS",
            Tab::Graphics => "DISPLAY, UPSCALING & FRAME GENERATION",
            Tab::Engine => "HURRICANE ENGINE & PERFORMANCE",
            Tab::Builds => "BUILDS, SAVES & CACHE MANAGER",
            Tab::Mods => "INSTALLED ASI MODS (MODS\\)",
            Tab::Credits => "COMMUNITY CREDITS & ATTRIBUTION",
        };
        let rows = rows_for_tab_full(ui.tab, cfg, hw, &ui.update_state, ui.heap_status, &ui.setup_report);
        let selected_idx = ui.selected.min(rows.len().saturating_sub(1));

        let hdr_mid = body_y0 + list_hdr_h * 0.52;
        let cur_num = if rows.is_empty() { "00".to_owned() } else { format!("{:02}", selected_idx + 1) };
        let tot_num = format!(" / {:02}", rows.len());
        let counter_font = (HEAD_FACE, px(14.0), 700);
        let cur_w = self.width(&cur_num, counter_font);
        let tot_w = self.width(&tot_num, counter_font);
        let counter_total_w = cur_w + tot_w;
        let sec_x = left_x0 + s(16.0);
        let sec_fit = self.fitted(sec_title, sec_font, (left_w - counter_total_w - s(46.0)).max(s(80.0)));
        self.text(sec_x, hdr_mid, &sec_fit, sec_font, PINK);
        let sec_w = self.width(&sec_fit, sec_font);
        let rule_x0 = sec_x + sec_w + s(12.0);
        let rule_x1 = left_x1 - s(16.0) - counter_total_w - s(12.0);
        if rule_x1 > rule_x0 + s(18.0) {
            self.fill_grad_h(rule_x0, hdr_mid, rule_x1, hdr_mid + one, (WHITE, 0.14), (WHITE, 0.0));
        }
        let cx_right = left_x1 - s(16.0);
        self.text_right(cx_right, hdr_mid, &tot_num, counter_font, DIM);
        self.text_right(cx_right - tot_w, hdr_mid, &cur_num, counter_font, WHITE);

        // Inset rows inside the Left Obsidian Card
        let list_y0 = body_y0 + list_hdr_h + s(2.0);
        let card_foot_h = if matches!(ui.tab, Tab::Mods | Tab::Setup) { s(42.0) } else { s(30.0) };
        let list_avail_h = (body_y1 - list_y0 - card_foot_h - s(4.0)).max(s(120.0));
        let row_h = if rows.is_empty() {
            s(44.0)
        } else {
            s(44.0).min(list_avail_h / rows.len() as f32).max(s(28.0))
        };

        let lbl_font = (BODY_FACE, px(14.0), 400);
        let lbl_bold = (BODY_FACE, px(14.0), 600);
        let val_font = (BODY_FACE, px(13.5), 600);
        let val_sub_font = (BODY_FACE, px(12.5), 400);
        let small_font = (HEAD_FACE, px(12.5), 700);

        let rx_in0 = left_x0 + s(12.0);
        let rx_in1 = left_x1 - s(12.0);
        let mut ry = list_y0;
        for (i, row) in rows.iter().enumerate() {
            if ry + row_h > body_y1 - card_foot_h + 1.0 {
                break;
            }
            let active = i == selected_idx;
            let hovered = !modal_open && ui.hover_row == Some(i);
            let rmid = ry + row_h * 0.5;
            let inset_y0 = ry + s(1.5);
            let inset_y1 = ry + row_h - s(1.5);

            if active {
                // Elevated dark-violet studio highlight row with 4px coral-pink left bar & rose rim.
                self.fill_grad_h(rx_in0, inset_y0, rx_in1, inset_y1, (ROW_SEL_L, 0.98), (ROW_SEL_R, 0.95));
                self.stroke_rect(rx_in0, inset_y0, rx_in1, inset_y1, one, PINK, 0.52);
                self.fill(rx_in0, inset_y0, rx_in0 + s(3.8).max(2.5), inset_y1, PINK, 1.0);
            } else if hovered {
                self.fill(rx_in0, inset_y0, rx_in1, inset_y1, ROW_HOV, 0.88);
                self.stroke_rect(rx_in0, inset_y0, rx_in1, inset_y1, one, WHITE, 0.14);
            } else {
                self.fill(rx_in0 + s(4.0), ry + row_h - one, rx_in1 - s(4.0), ry + row_h, WHITE, 0.07);
            }

            let rfont = if active { lbl_bold } else { lbl_font };
            let ink = if active { WHITE } else { BODY_TEXT };
            let val_ink = if active { WHITE } else { BODY_TEXT };
            let arrow_ink = if active { PINK } else { LILAC };
            let lbl_x = rx_in0 + s(14.0);

            match &row.kind {
                RowKind::Toggle(on) | RowKind::ModToggle { enabled: on } => {
                    let pill_w = s(38.0);
                    let pill_h = s(19.0);
                    let px1 = rx_in1 - s(12.0);
                    let px0 = px1 - pill_w;
                    let py0 = rmid - pill_h * 0.5;
                    if *on {
                        self.round_pill(px0, py0, px1, py0 + pill_h, PINK, 1.0);
                    } else {
                        self.round_pill(px0, py0, px1, py0 + pill_h, SWITCH_OFF, 0.96);
                        self.rounded_outline(px0, py0, px1, py0 + pill_h, pill_h * 0.5, one, WHITE, if active { 0.36 } else { 0.18 });
                    }
                    let kr = pill_h * 0.36;
                    let kx = if *on { px1 - pill_h * 0.5 } else { px0 + pill_h * 0.5 };
                    self.circle(kx, rmid, kr, WHITE, 0.98);
                    let state_str = if *on { "On" } else { "Off" };
                    let state_ink = if *on {
                        if active { WHITE } else { MINT }
                    } else if active {
                        LILAC
                    } else {
                        DIM
                    };
                    let state_w = self.width(state_str, val_font);
                    let state_right = px0 - s(10.0);
                    self.text_right(state_right, rmid, state_str, val_font, state_ink);

                    let lbl_max = (state_right - state_w - lbl_x - s(14.0)).max(s(80.0));
                    let lbl_fit = self.fitted(&row.label, rfont, lbl_max);
                    self.text(lbl_x, rmid, &lbl_fit, rfont, ink);

                    if !modal_open {
                        hits.push(HitRect {
                            x0: rx_in0,
                            y0: ry,
                            x1: rx_in1,
                            y1: ry + row_h,
                            action: Action::RowClick(i, 1),
                            row_idx: Some(i),
                        });
                    }
                }
                RowKind::Picker { value, count } => {
                    let can_open = *count > 0 && picker_meta(row.id, cfg, hw).is_some();
                    let open_w = if can_open { s(24.0) } else { 0.0 };
                    let open_x1 = rx_in1 - s(10.0);
                    let open_x0 = open_x1 - open_w;
                    let r_chev = if can_open { open_x0 - s(12.0) } else { rx_in1 - s(14.0) };
                    let l_chev = r_chev - s(18.0);

                    if can_open {
                        let bh = s(22.0).min(row_h - s(10.0));
                        let by0 = rmid - bh * 0.5;
                        let by1 = by0 + bh;
                        let open_hov = !modal_open && ui.hover_action == Some(Action::OpenPicker(row.id, i));
                        let (obg, orim, orim_a, ofg) = if open_hov {
                            (PINK, PINK, 1.0, SELECT_INK)
                        } else if active {
                            (PILL_BG, PINK, 0.62, PINK)
                        } else {
                            (RECESS_BG, WHITE, 0.16, LILAC)
                        };
                        self.rounded_rect(open_x0, by0, open_x1, by1, s(4.0), obg, 0.96);
                        self.rounded_outline(open_x0, by0, open_x1, by1, s(4.0), one, orim, orim_a);
                        self.chevron_v((open_x0 + open_x1) * 0.5, rmid, s(7.5), 1.0, ofg, 0.96);
                    }

                    self.chevron(l_chev, rmid, s(8.0), -1.0, arrow_ink, 0.92);
                    self.chevron(r_chev, rmid, s(8.0), 1.0, arrow_ink, 0.92);

                    let val_right = l_chev - s(11.0);
                    let avail = (val_right - lbl_x - s(14.0)).max(s(120.0));
                    let lbl_nat = self.width(&row.label, rfont);
                    let lbl_budget = lbl_nat.min(avail * 0.46).max(s(90.0));
                    let val_budget = (avail - lbl_budget).max(s(80.0));
                    let lbl_fit = self.fitted(&row.label, rfont, lbl_budget);
                    let val_fit = self.fitted(value, val_font, val_budget);
                    self.text(lbl_x, rmid, &lbl_fit, rfont, ink);
                    self.text_right(val_right, rmid, &val_fit, val_font, val_ink);

                    if !modal_open {
                        hits.push(HitRect {
                            x0: l_chev - s(9.5),
                            y0: ry,
                            x1: l_chev + s(9.0),
                            y1: ry + row_h,
                            action: Action::RowClick(i, -1),
                            row_idx: Some(i),
                        });
                        hits.push(HitRect {
                            x0: r_chev - s(9.0),
                            y0: ry,
                            x1: r_chev + s(9.5),
                            y1: ry + row_h,
                            action: Action::RowClick(i, 1),
                            row_idx: Some(i),
                        });
                        let body_action = if can_open { Action::OpenPicker(row.id, i) } else { Action::RowClick(i, 1) };
                        hits.push(HitRect {
                            x0: rx_in0,
                            y0: ry,
                            x1: l_chev - s(9.5),
                            y1: ry + row_h,
                            action: body_action,
                            row_idx: Some(i),
                        });
                        if can_open {
                            hits.push(HitRect {
                                x0: open_x0 - s(2.0),
                                y0: ry,
                                x1: rx_in1,
                                y1: ry + row_h,
                                action: Action::OpenPicker(row.id, i),
                                row_idx: Some(i),
                            });
                        }
                    }
                }
                RowKind::Path { value, valid } => {
                    let btn_w = s(78.0);
                    let btn_h = s(23.0).min(row_h - s(9.0));
                    let bx1 = rx_in1 - s(10.0);
                    let bx0 = bx1 - btn_w;
                    let by0 = rmid - btn_h * 0.5;
                    let by1 = by0 + btn_h;
                    let bhov = !modal_open && ui.hover_action == Some(Action::BrowseGameDir);
                    if bhov {
                        self.rounded_rect(bx0, by0, bx1, by1, s(4.5), PINK, 0.98);
                        self.text_center((bx0 + bx1) * 0.5, rmid, "BROWSE", small_font, SELECT_INK);
                    } else {
                        self.rounded_rect(bx0, by0, bx1, by1, s(4.5), if active { PILL_BG } else { RECESS_BG }, 0.96);
                        self.rounded_outline(bx0, by0, bx1, by1, s(4.5), one, PINK, if active { 0.80 } else { 0.52 });
                        self.text_center((bx0 + bx1) * 0.5, rmid, "BROWSE", small_font, if active { WHITE } else { PINK_LIGHT });
                    }

                    let dot_x = bx0 - s(11.0);
                    #[cfg(test)]
                    let path_ok = *valid || ui.preview_launch_ready;
                    #[cfg(not(test))]
                    let path_ok = *valid;
                    self.circle(dot_x, rmid, s(3.6), if path_ok { MINT } else { WARN_RED }, 0.98);

                    let val_right = dot_x - s(10.0);
                    let avail = (val_right - lbl_x - s(14.0)).max(s(120.0));
                    let lbl_nat = self.width(&row.label, rfont);
                    let lbl_budget = lbl_nat.min(avail * 0.44).max(s(90.0));
                    let val_budget = (avail - lbl_budget).max(s(80.0));
                    let lbl_fit = self.fitted(&row.label, rfont, lbl_budget);
                    let path_fit = self.fitted(value, val_sub_font, val_budget);
                    self.text(lbl_x, rmid, &lbl_fit, rfont, ink);
                    self.text_right(val_right, rmid, &path_fit, val_sub_font, if active { WHITE } else { LILAC });

                    if !modal_open {
                        hits.push(HitRect {
                            x0: rx_in0,
                            y0: ry,
                            x1: rx_in1,
                            y1: ry + row_h,
                            action: Action::BrowseGameDir,
                            row_idx: Some(i),
                        });
                    }
                }
                RowKind::ActionButton { value, button, action, ok } => {
                    let btn_tw = self.width(button, small_font);
                    let btn_w = (btn_tw + s(20.0)).max(s(78.0)).min(s(112.0));
                    let btn_h = s(23.0).min(row_h - s(9.0));
                    let bx1 = rx_in1 - s(10.0);
                    let bx0 = bx1 - btn_w;
                    let by0 = rmid - btn_h * 0.5;
                    let by1 = by0 + btn_h;
                    let bhov = !modal_open && ui.hover_action == Some(*action);
                    if bhov {
                        self.rounded_rect(bx0, by0, bx1, by1, s(4.5), PINK, 0.98);
                        self.text_center((bx0 + bx1) * 0.5, rmid, button, small_font, SELECT_INK);
                    } else {
                        self.rounded_rect(bx0, by0, bx1, by1, s(4.5), if active { PILL_BG } else { RECESS_BG }, 0.96);
                        self.rounded_outline(bx0, by0, bx1, by1, s(4.5), one, PINK, if active { 0.80 } else { 0.52 });
                        self.text_center((bx0 + bx1) * 0.5, rmid, button, small_font, if active { WHITE } else { PINK_LIGHT });
                    }

                    let dot_x = bx0 - s(11.0);
                    self.circle(dot_x, rmid, s(3.6), if *ok { MINT } else { LILAC }, 0.98);

                    let val_right = dot_x - s(10.0);
                    let avail = (val_right - lbl_x - s(14.0)).max(s(120.0));
                    let lbl_nat = self.width(&row.label, rfont);
                    let lbl_budget = lbl_nat.min(avail * 0.52).max(s(100.0));
                    let val_budget = (avail - lbl_budget).max(s(70.0));
                    let lbl_fit = self.fitted(&row.label, rfont, lbl_budget);
                    let val_fit = self.fitted(value, val_sub_font, val_budget);
                    self.text(lbl_x, rmid, &lbl_fit, rfont, ink);
                    self.text_right(val_right, rmid, &val_fit, val_sub_font, if active { WHITE } else { LILAC });

                    if !modal_open {
                        hits.push(HitRect {
                            x0: rx_in0,
                            y0: ry,
                            x1: rx_in1,
                            y1: ry + row_h,
                            action: *action,
                            row_idx: Some(i),
                        });
                    }
                }
                RowKind::HealthCheck { status, badge, value, action } => {
                    let (dot_col, bdg_bg, bdg_fg) = match status {
                        crate::setup::CheckLevel::Ok => (MINT, MINT_BG, MINT),
                        crate::setup::CheckLevel::Warn => (AMBER, AMBER_BG, AMBER),
                        crate::setup::CheckLevel::Fix => (WARN_RED, WARN_BG, WARN_RED),
                        crate::setup::CheckLevel::Checking => (LILAC, NEUTRAL_BG, LILAC),
                    };

                    // Optional right-aligned 1-click fix button
                    let mut val_right = rx_in1 - s(12.0);
                    if let Some((btn_lbl, act)) = action {
                        let btn_tw = self.width(btn_lbl, small_font);
                        let btn_w = (btn_tw + s(18.0)).max(s(74.0)).min(s(106.0));
                        let btn_h = s(22.0).min(row_h - s(9.0));
                        let bx1 = rx_in1 - s(10.0);
                        let bx0 = bx1 - btn_w;
                        let by0 = rmid - btn_h * 0.5;
                        let by1 = by0 + btn_h;
                        let bhov = !modal_open && ui.hover_action == Some(*act);
                        if bhov {
                            self.rounded_rect(bx0, by0, bx1, by1, s(4.5), PINK, 0.98);
                            self.text_center((bx0 + bx1) * 0.5, rmid, btn_lbl, small_font, SELECT_INK);
                        } else {
                            self.rounded_rect(bx0, by0, bx1, by1, s(4.5), if active { PILL_BG } else { RECESS_BG }, 0.96);
                            self.rounded_outline(bx0, by0, bx1, by1, s(4.5), one, dot_col, if active { 0.85 } else { 0.60 });
                            self.text_center((bx0 + bx1) * 0.5, rmid, btn_lbl, small_font, if active { WHITE } else { dot_col });
                        }
                        if !modal_open {
                            hits.push(HitRect {
                                x0: bx0,
                                y0: by0 - s(2.0),
                                x1: bx1,
                                y1: by1 + s(2.0),
                                action: *act,
                                row_idx: Some(i),
                            });
                        }
                        val_right = bx0 - s(12.0);
                    }

                    // Left glowing status dot + check label + inline status pill badge (OK / WARN / FIX)
                    let dot_x = lbl_x + s(4.0);
                    self.circle(dot_x, rmid, s(3.8), dot_col, 0.98);
                    let text_x = lbl_x + s(15.0);

                    let bdg_font = (HEAD_FACE, px(11.0), 700);
                    let bdg_w = (self.width(badge, bdg_font) + s(14.0)).max(s(30.0));
                    let bdg_h = s(17.5).min(row_h - s(10.0));
                    let avail = (val_right - text_x - bdg_w - s(22.0)).max(s(110.0));
                    let lbl_nat = self.width(&row.label, rfont);
                    let lbl_budget = lbl_nat.min(avail * 0.56).max(s(90.0));
                    let val_budget = (avail - lbl_budget).max(s(70.0));
                    let lbl_fit = self.fitted(&row.label, rfont, lbl_budget);
                    let lbl_draw_w = self.width(&lbl_fit, rfont);
                    self.text(text_x, rmid, &lbl_fit, rfont, ink);

                    let bx0 = text_x + lbl_draw_w + s(8.0);
                    let bx1 = bx0 + bdg_w;
                    let by0 = rmid - bdg_h * 0.5;
                    self.rounded_rect(bx0, by0, bx1, by0 + bdg_h, s(3.8), bdg_bg, 0.98);
                    self.rounded_outline(bx0, by0, bx1, by0 + bdg_h, s(3.8), one, bdg_fg, 0.58);
                    self.text_center((bx0 + bx1) * 0.5, rmid, badge, bdg_font, bdg_fg);

                    let val_fit = self.fitted(value, val_sub_font, val_budget);
                    self.text_right(val_right, rmid, &val_fit, val_sub_font, if active { WHITE } else { LILAC });

                    if !modal_open {
                        hits.push(HitRect {
                            x0: rx_in0,
                            y0: ry,
                            x1: rx_in1,
                            y1: ry + row_h,
                            action: Action::RowClick(i, 0),
                            row_idx: Some(i),
                        });
                    }
                }
                RowKind::Info(val) => {
                    let val_right = rx_in1 - s(12.0);
                    let avail = (val_right - lbl_x - s(14.0)).max(s(120.0));
                    let val_nat = self.width(val, val_sub_font);
                    let val_budget = val_nat.min(avail * 0.44).max(s(70.0));
                    let lbl_budget = (avail - val_budget).max(s(90.0));
                    let val_fit = self.fitted(val, val_sub_font, val_budget);
                    let lbl_fit = self.fitted(&row.label, rfont, lbl_budget);
                    self.text_right(val_right, rmid, &val_fit, val_sub_font, if active { PINK_LIGHT } else { LILAC });
                    self.text(lbl_x, rmid, &lbl_fit, rfont, ink);
                    if !modal_open {
                        hits.push(HitRect {
                            x0: rx_in0,
                            y0: ry,
                            x1: rx_in1,
                            y1: ry + row_h,
                            action: Action::RowClick(i, 0),
                            row_idx: Some(i),
                        });
                    }
                }
            }

            ry += row_h;
        }

        // Left Card bottom strip (quiet Studio navigation footer, or Refresh Mods bar on Mods tab).
        let lfoot_y0 = body_y1 - card_foot_h;
        self.fill(left_x0 + s(12.0), lfoot_y0, left_x1 - s(12.0), lfoot_y0 + one, WHITE, 0.09);
        let lfoot_mid = (lfoot_y0 + body_y1) * 0.5;
        if ui.tab == Tab::Mods {
            let rx0 = left_x0 + s(14.0);
            let ry0 = lfoot_y0 + s(7.0);
            let rx1 = rx0 + s(118.0);
            let ry1 = body_y1 - s(7.0);
            let hov = !modal_open && ui.hover_action == Some(Action::RefreshMods);
            self.rounded_rect(rx0, ry0, rx1, ry1, s(4.5), if hov { TAB_ACTIVE } else { PILL_BG }, 0.96);
            self.rounded_outline(rx0, ry0, rx1, ry1, s(4.5), one, if hov { PINK } else { WHITE }, if hov { 0.85 } else { 0.22 });
            self.text_center((rx0 + rx1) * 0.5, (ry0 + ry1) * 0.5, "REFRESH MODS", small_font, if hov { PINK } else { WHITE });
            if !modal_open {
                hits.push(HitRect {
                    x0: rx0,
                    y0: ry0,
                    x1: rx1,
                    y1: ry1,
                    action: Action::RefreshMods,
                    row_idx: None,
                });
            }
            let vh_txt = if cfg.has_vice_hook { "ViceHook.dll: Detected" } else { "ViceHook.dll: Not found" };
            let vh_fit = self.fitted(vh_txt, val_sub_font, (left_x1 - rx1 - s(24.0)).max(s(80.0)));
            self.text(rx1 + s(14.0), lfoot_mid, &vh_fit, val_sub_font, if cfg.has_vice_hook { MINT } else { LILAC });
        } else if ui.tab == Tab::Setup {
            let rx0 = left_x0 + s(14.0);
            let ry0 = lfoot_y0 + s(7.0);
            let rx1 = rx0 + s(112.0);
            let ry1 = body_y1 - s(7.0);
            let hov = !modal_open && ui.hover_action == Some(Action::RescanPcSetup);
            self.rounded_rect(rx0, ry0, rx1, ry1, s(4.5), if hov { TAB_ACTIVE } else { PILL_BG }, 0.96);
            self.rounded_outline(rx0, ry0, rx1, ry1, s(4.5), one, if hov { PINK } else { WHITE }, if hov { 0.85 } else { 0.22 });
            self.text_center((rx0 + rx1) * 0.5, (ry0 + ry1) * 0.5, "RE-SCAN PC", small_font, if hov { PINK } else { WHITE });
            if !modal_open {
                hits.push(HitRect {
                    x0: rx0,
                    y0: ry0,
                    x1: rx1,
                    y1: ry1,
                    action: Action::RescanPcSetup,
                    row_idx: None,
                });
            }
            let (lvl, ok_n, tot_n) = ui.setup_report.overall_summary(cfg, hw, ui.heap_status);
            let (sum_txt, sum_col) = match lvl {
                crate::setup::CheckLevel::Ok => (format!("{ok_n} / {tot_n} checks passed — PC is ready to play"), MINT),
                crate::setup::CheckLevel::Warn => (format!("{ok_n} / {tot_n} passed — review highlighted note(s)"), AMBER),
                crate::setup::CheckLevel::Fix => (format!("{ok_n} / {tot_n} passed — action needed on FIX row"), WARN_RED),
                crate::setup::CheckLevel::Checking => (format!("{ok_n} / {tot_n} passed — finishing probe…"), LILAC),
            };
            let sum_fit = self.fitted(&sum_txt, val_sub_font, (left_x1 - rx1 - s(24.0)).max(s(80.0)));
            self.text(rx1 + s(14.0), lfoot_mid, &sum_fit, val_sub_font, sum_col);
        } else {
            let nav_hint = "Click Row · ← / → Quick-Step · Enter Open List";
            self.text(left_x0 + s(16.0), lfoot_mid, "Changes save automatically", (BODY_FACE, px(11.5), 400), DIM);
            self.text_right(left_x1 - s(16.0), lfoot_mid, nav_hint, (BODY_FACE, px(11.5), 400), DIM);
        }

        // ========================================== 4. Right Column (Studio Inspector + Summary)
        let cpad = s(16.0);
        let q_h = s(32.0);
        let q_y1 = body_y1;
        let q_y0 = q_y1 - q_h;

        // Card 1: Setting Inspector (Framed Obsidian Glass + 3px Coral-Pink Top Cap + Top-Right Impact Pill)
        let is_credits_tab = ui.tab == Tab::Credits;
        let ins_y0 = body_y0;
        let ins_h = if is_credits_tab {
            ((q_y0 - body_y0 - s(10.0)) * 0.59).max(s(220.0))
        } else {
            s(216.0).min((q_y0 - body_y0) * 0.47)
        };
        let ins_y1 = ins_y0 + ins_h;
        self.fill_grad_y(right_x0, ins_y0, right_x1, ins_y1, CARD_TOP, CARD_BOT, 0.95);
        self.stroke_rect(right_x0, ins_y0, right_x1, ins_y1, one, WHITE, 0.13);
        self.fill(right_x0, ins_y0, right_x1, ins_y0 + s(3.0).max(2.0), PINK, 0.98);

        if let Some(cur) = rows.get(selected_idx) {
            let title_mid = ins_y0 + s(24.0);
            // Top-right status / thermal pill badge (matching F10 Studio LIVE / RESTART REQUIRED pills).
            let mut title_room = right_w - cpad * 2.0;
            if let Some((_, lvl)) = &cur.impact {
                let (b_txt, b_ink, b_bg) = match lvl {
                    ImpactLevel::Cool => ("COOL & SAFE", MINT, MINT_BG),
                    ImpactLevel::Neutral => ("BALANCED", LILAC, NEUTRAL_BG),
                    ImpactLevel::Warm => ("WARMER", AMBER, AMBER_BG),
                    ImpactLevel::Hot => ("HIGH LOAD", WARN_RED, WARN_BG),
                };
                let bf = (HEAD_FACE, px(11.5), 700);
                let bw = self.width(b_txt, bf) + s(16.0);
                let bh = s(20.0);
                let bx1 = right_x1 - cpad;
                let bx0 = bx1 - bw;
                let by0 = title_mid - bh * 0.5;
                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(4.0), b_bg, 0.96);
                self.rounded_outline(bx0, by0, bx1, by0 + bh, s(4.0), one, b_ink, 0.58);
                self.text_center((bx0 + bx1) * 0.5, title_mid, b_txt, bf, b_ink);
                title_room = (bx0 - (right_x0 + cpad) - s(12.0)).max(s(100.0));
            }
            let t_fit = self.fitted(&cur.desc_title, (HEAD_FACE, px(17.5), 700), title_room);
            self.text(right_x0 + cpad, title_mid, &t_fit, (HEAD_FACE, px(17.5), 700), WHITE);
            // Fading coral-pink signature rule under inspector title.
            self.fill_grad_h(
                right_x0 + cpad,
                ins_y0 + s(39.0),
                right_x1 - cpad,
                ins_y0 + s(39.0) + s(1.4).max(1.0),
                (PINK, 0.80),
                (PINK, 0.0),
            );

            let hint_y0 = ins_y1 - s(26.0);
            let has_impact = cur.impact.is_some();
            let impact_h = s(26.0);
            let impact_y0 = hint_y0 - impact_h - s(8.0);
            let text_limit_y = if has_impact { impact_y0 - s(6.0) } else { hint_y0 - s(4.0) };

            let desc_font = (BODY_FACE, px(13.0), 400);
            let lines = self.wrap(&cur.desc_body, desc_font, right_w - cpad * 2.0);
            let max_lines = if is_credits_tab { 10 } else { 4 };
            let mut dy = ins_y0 + s(54.0);
            for line in lines.iter().take(max_lines) {
                if dy + s(10.0) > text_limit_y {
                    break;
                }
                self.text(right_x0 + cpad, dy, line, desc_font, BODY_TEXT);
                dy += s(18.5);
            }

            // Framed dark-glass Thermal & Hardware Impact Callout Box (matching F10 Studio callout card).
            if let Some((imp_txt, lvl)) = &cur.impact {
                let accent = match lvl {
                    ImpactLevel::Cool => MINT,
                    ImpactLevel::Neutral => LILAC,
                    ImpactLevel::Warm => AMBER,
                    ImpactLevel::Hot => WARN_RED,
                };
                let bx0 = right_x0 + cpad;
                let bx1 = right_x1 - cpad;
                let by0 = impact_y0;
                let by1 = impact_y0 + impact_h;
                self.fill(bx0, by0, bx1, by1, CALLOUT_BG, 0.96);
                self.stroke_rect(bx0, by0, bx1, by1, one, WHITE, 0.10);
                self.fill(bx0, by0, bx0 + s(3.2).max(2.0), by1, accent, 0.98);
                let imp_font = (HEAD_FACE, px(12.5), 700);
                let imp_fit = self.fitted(imp_txt, imp_font, (bx1 - bx0 - s(16.0)).max(s(40.0)));
                self.text(bx0 + s(10.0), (by0 + by1) * 0.5 + s(0.5), &imp_fit, imp_font, accent);
            }

            // Recessed bottom contextual hint bar inside Inspector Card.
            self.fill(right_x0 + one, hint_y0, right_x1 - one, ins_y1 - one, RECESS_BG, 0.90);
            self.fill(right_x0 + one, hint_y0, right_x1 - one, hint_y0 + one, WHITE, 0.09);
            let hint_txt = match &cur.kind {
                RowKind::Picker { count, .. } if *count > 0 => {
                    format!("▾ Click row or press Enter to open list ({count} options)  ·  ←/→ step")
                }
                RowKind::Picker { .. } => "No snapshots or entries available yet".to_owned(),
                RowKind::Toggle(_) | RowKind::ModToggle { .. } => "Click row or press Enter to toggle On / Off".to_owned(),
                RowKind::Path { .. } => "Click row or BROWSE to pick your game directory".to_owned(),
                RowKind::ActionButton { button, .. } => format!("Click row or {button} button to run action"),
                RowKind::Info(_) if is_credits_tab => {
                    "Click or use ↑/↓ to browse community credits · Click OPEN for GitHub links".to_owned()
                }
                RowKind::Info(_) => "Drop .asi files into mods\\ and click Refresh Mods".to_owned(),
                RowKind::HealthCheck { action: Some((btn, _)), .. } => format!("Press Enter or click {btn} to resolve, or click RE-SCAN PC"),
                RowKind::HealthCheck { action: None, .. } => "Use ↑ / ↓ to inspect each system check · Click RE-SCAN PC anytime".to_owned(),
            };
            let hint_fit = self.fitted(&hint_txt, (BODY_FACE, px(11.5), 400), right_w - cpad * 2.0);
            self.text(right_x0 + cpad, (hint_y0 + ins_y1) * 0.5, &hint_fit, (BODY_FACE, px(11.5), 400), PINK_LIGHT);
        }

        // Card 2: System & Graphics Summary (Framed Obsidian Glass + Recessed Spec Panel)
        let card_y0 = ins_y1 + s(12.0);
        let card_y1 = q_y0 - s(10.0);
        self.fill_grad_y(right_x0, card_y0, right_x1, card_y1, CARD_TOP, CARD_BOT, 0.95);
        self.stroke_rect(right_x0, card_y0, right_x1, card_y1, one, WHITE, 0.13);
        self.fill(right_x0, card_y0, right_x1, card_y0 + s(2.5).max(2.0), PINK, 0.85);

        let tier = cfg.profile.resolved(hw);
        let plan = compute_tuning(tier, hw);
        let card_hdr_mid = card_y0 + s(22.0);
        let (card2_title, card2_badge) = if is_credits_tab {
            ("FLOWER IN A HURRICANE", "GPL-3.0")
        } else if cfg.advanced_info {
            ("ACTIVE TECHNICAL PROFILE", tier.name())
        } else {
            ("YOUR PC & GRAPHICS SUMMARY", tier.name())
        };
        let tier_txt = card2_badge.to_ascii_uppercase();
        let tier_font = (HEAD_FACE, px(11.5), 700);
        let tier_bw = self.width(&tier_txt, tier_font) + s(16.0);
        let tier_bh = s(19.0);
        let tier_x1 = right_x1 - cpad;
        let tier_x0 = tier_x1 - tier_bw;
        let tier_y0 = card_hdr_mid - tier_bh * 0.5;
        self.rounded_rect(tier_x0, tier_y0, tier_x1, tier_y0 + tier_bh, s(4.0), MINT_BG, 0.96);
        self.rounded_outline(tier_x0, tier_y0, tier_x1, tier_y0 + tier_bh, s(4.0), one, MINT, 0.52);
        self.text_center((tier_x0 + tier_x1) * 0.5, card_hdr_mid, &tier_txt, tier_font, MINT);

        let c2_title_room = (tier_x0 - (right_x0 + cpad) - s(10.0)).max(s(80.0));
        let c2_fit = self.fitted(card2_title, (HEAD_FACE, px(15.0), 700), c2_title_room);
        self.text(right_x0 + cpad, card_hdr_mid, &c2_fit, (HEAD_FACE, px(15.0), 700), WHITE);
        self.fill_grad_h(
            right_x0 + cpad,
            card_y0 + s(36.0),
            right_x1 - cpad,
            card_y0 + s(36.0) + one,
            (PINK, 0.65),
            (PINK, 0.0),
        );

        let enabled_mods = cfg.mods.iter().filter(|m| m.enabled).count();
        let cache_ready = if cfg.cache_pipelines_mb > 1 {
            format!("Ready ({} MB)", cfg.cache_pipelines_mb)
        } else if cfg.cache_pipelines_mb > 0 || cfg.cache_shaders_mb > 0 {
            "Ready".into()
        } else {
            "First Boot".into()
        };
        let specs: Vec<(&str, String, Rgb)> = if is_credits_tab {
            let short_ver = BUILD_TAG.strip_prefix("Hurricane-").unwrap_or(BUILD_TAG);
            vec![
                ("Maintainer", "-Kham-".into(), WHITE),
                ("Engineering", format!("Google Gemini (Community Build · v1 → {short_ver})"), BODY_TEXT),
                ("Legal Safety", "Zero Game Files · Zero Copyrighted Art · No Donations".into(), MINT),
                ("Open License", "GPL-3.0-or-later · Full Upstream Attribution".into(), LILAC),
            ]
        } else if cfg.advanced_info {
            let (fg_lbl, fg_val, fg_col) = if hw.vendor == crate::hw::GpuVendor::Nvidia {
                (
                    "Reflex Pre-Tick",
                    if cfg.reflex_sleep_off { "OFF (+4–6 base FPS)".into() } else { "ON (Legacy)".into() },
                    if cfg.reflex_sleep_off { MINT } else { LILAC },
                )
            } else if hw.vendor == crate::hw::GpuVendor::Amd {
                (
                    "AMD Anti-Lag 2",
                    if cfg.amd_anti_lag2 { "ON (FSR FG Ready)".into() } else { "OFF".into() },
                    if cfg.amd_anti_lag2 { MINT } else { LILAC },
                )
            } else {
                (
                    "GPU / FSR Path",
                    if cfg.upscaler == "fsr" { "FSR 3.1 Auto".into() } else { "Portable Heap Safe".into() },
                    MINT,
                )
            };
            let commit_txt = if hw.commit_ok() {
                format!("{} GB OK · {cache_ready}", hw.commit_gb)
            } else {
                format!("{} GB LOW (<48 GB!)", hw.commit_gb)
            };
            vec![
                ("GPU / Output", format!("{} ({:.0} GB) · {}", hw.vendor.label(), hw.vram_gb().round(), cfg.resolution_display_label(hw)), WHITE),
                ("Active Build", cfg.archived_builds.iter().find(|b| b.is_active).map(|b| b.label.clone()).unwrap_or_else(|| BUILD_TAG.to_owned()), WHITE),
                ("Mips / Workers", format!("{} MB · {} list / {} compile", cfg.effective_kept_mips_mb(hw), plan.defer_threads, cfg.effective_preload_threads(hw)), BODY_TEXT),
                (fg_lbl, fg_val, fg_col),
                ("Commit / Cache", commit_txt, if hw.commit_ok() { MINT } else { WARN_RED }),
                ("Saves / Mods", format!("{} saves · {} mods", cfg.save_file_count, enabled_mods), if cfg.save_file_count > 0 { MINT } else { LILAC }),
            ]
        } else {
            let upsc_str = match cfg.upscaler.as_str() {
                "dlss" if hw.vendor == crate::hw::GpuVendor::Nvidia => format!("DLSS {} · FG {}", title_case(&cfg.upscaler_mode), cfg.frame_generation.to_ascii_uppercase()),
                "fsr" | "dlss" => format!("FSR {} · FG {}", title_case(&cfg.upscaler_mode), cfg.frame_generation.to_ascii_uppercase()),
                _ => "Console Scaler".to_owned(),
            };
            let preload_col = match cfg.preload_threads.as_str() {
                "low" | "medium" => MINT,
                "high" => AMBER,
                _ => WARN_RED,
            };
            let res_col = if cfg.resolution_exceeds_monitor(hw) { WARN_RED } else { WHITE };
            vec![
                ("Resolution & Cap", format!("{} · {} FPS", cfg.resolution_display_label(hw), cfg.frame_rate), res_col),
                ("Upscaling & FG", upsc_str, BODY_TEXT),
                ("Quality Preset", if cfg.console == "series-s" { "Xbox Series S (Cooler)".into() } else { "Xbox Series X (Full)".into() }, WHITE),
                ("Shader CPU Load", cfg.preload_threads_label(hw), preload_col),
                ("Shaders / Memory", if hw.commit_ok() { format!("{cache_ready} · {} GB RAM OK", hw.ram_gb) } else { format!("Low Virtual Memory ({} GB)", hw.commit_gb) }, if hw.commit_ok() { MINT } else { WARN_RED }),
                ("Saves & Mods", format!("{} saves · {} mods", cfg.save_file_count, enabled_mods), if cfg.save_file_count > 0 { MINT } else { LILAC }),
            ]
        };

        // Recessed dark inner spec panel (exact match with F10 Studio OPTIONS recess panel!).
        let rec_x0 = right_x0 + cpad;
        let rec_x1 = right_x1 - cpad;
        let rec_y0 = card_y0 + s(44.0);
        let rec_y1 = (card_y1 - s(12.0)).max(rec_y0 + s(40.0));
        self.rounded_rect(rec_x0, rec_y0, rec_x1, rec_y1, s(5.0), RECESS_BG, 0.94);
        self.rounded_outline(rec_x0, rec_y0, rec_x1, rec_y1, s(5.0), one, WHITE, 0.09);

        let inner_pad = s(12.0);
        let spec_count = specs.len().max(1);
        let spec_step = ((rec_y1 - rec_y0 - s(8.0)) / spec_count as f32).clamp(s(20.0), s(34.0));
        let k_font = (BODY_FACE, px(12.0), 400);
        let v_font = (BODY_FACE, px(12.5), 600);
        let mut sy = rec_y0 + s(4.0) + spec_step * 0.5;
        for (idx, (k_lbl, v_txt, v_col)) in specs.iter().enumerate() {
            if sy + s(7.0) > rec_y1 {
                break;
            }
            if idx > 0 {
                let div_y = sy - spec_step * 0.5;
                self.fill(rec_x0 + inner_pad, div_y, rec_x1 - inner_pad, div_y + one, WHITE, 0.06);
            }
            let kw = self.width(k_lbl, k_font);
            self.text(rec_x0 + inner_pad, sy, k_lbl, k_font, DIM);
            let v_room = ((rec_x1 - rec_x0) - inner_pad * 2.0 - kw - s(12.0)).max(s(70.0));
            let fit_v = self.fitted(v_txt, v_font, v_room);
            self.text_right(rec_x1 - inner_pad, sy, &fit_v, v_font, *v_col);
            sy += spec_step;
        }

        // Sleek dark-glass quick-open utility bar aligned to bottom of right column.
        let qgap = s(8.0);
        let qw = (right_w - qgap * 2.0) / 3.0;
        for (idx, (lbl, act)) in [
            ("OPEN LOGS", Action::OpenLogs),
            ("OPEN MODS", Action::OpenMods),
            ("OPEN FOLDER", Action::OpenRoot),
        ]
        .into_iter()
        .enumerate()
        {
            let qx0 = right_x0 + idx as f32 * (qw + qgap);
            let qx1 = qx0 + qw;
            let hov = !modal_open && ui.hover_action == Some(act);
            self.rounded_rect(qx0, q_y0, qx1, q_y1, s(4.5), if hov { TAB_ACTIVE } else { CARD_TOP }, 0.95);
            self.rounded_outline(qx0, q_y0, qx1, q_y1, s(4.5), one, if hov { PINK } else { WHITE }, if hov { 0.85 } else { 0.14 });
            self.text_center((qx0 + qx1) * 0.5, (q_y0 + q_y1) * 0.5, lbl, small_font, if hov { PINK } else { BODY_TEXT });
            if !modal_open {
                hits.push(HitRect {
                    x0: qx0,
                    y0: q_y0,
                    x1: qx1,
                    y1: q_y1,
                    action: act,
                    row_idx: None,
                });
            }
        }

        // ================================================== 5. Solid Obsidian Footer Bar
        self.fill(0.0, foot_y0, fw, fh, FOOT_BG, 0.98);
        self.fill(0.0, foot_y0, fw, foot_y0 + one, WHITE, 0.12);

        let fmid = (foot_y0 + fh) * 0.5;
        let log_w = s(106.0);
        let launch_w = s(212.0);
        let launch_x1 = fw - margin;
        let launch_x0 = launch_x1 - launch_w;
        let log_x1 = launch_x0 - s(10.0);
        let log_x0 = log_x1 - log_w;
        let btn_y0 = foot_y0 + s(11.0);
        let btn_y1 = fh - s(11.0);

        let dot_col = if ui.running_pid.is_some() {
            PINK
        } else if ui.status_is_error {
            WARN_RED
        } else {
            MINT
        };
        self.circle(margin + s(5.0), fmid, s(4.0), dot_col, 0.98);
        let status_room = (log_x0 - margin - s(32.0)).max(s(140.0));
        let status_fit = self.fitted(&ui.status_text, (BODY_FACE, px(13.0), 400), status_room);
        self.text(margin + s(17.0), fmid, &status_fit, (BODY_FACE, px(13.0), 400), BODY_TEXT);

        let log_hov = !modal_open && ui.hover_action == Some(Action::ViewPlayLog);
        self.rounded_rect(log_x0, btn_y0, log_x1, btn_y1, s(5.0), if log_hov { TAB_ACTIVE } else { CARD_TOP }, 0.96);
        self.rounded_outline(log_x0, btn_y0, log_x1, btn_y1, s(5.0), one, if log_hov { PINK } else { WHITE }, if log_hov { 0.85 } else { 0.18 });
        self.text_center((log_x0 + log_x1) * 0.5, fmid, "PLAY.LOG", small_font, if log_hov { PINK } else { BODY_TEXT });
        if !modal_open {
            hits.push(HitRect {
                x0: log_x0,
                y0: btn_y0,
                x1: log_x1,
                y1: btn_y1,
                action: Action::ViewPlayLog,
                row_idx: None,
            });
        }

        #[cfg(test)]
        let can_launch = ui.running_pid.is_none()
            && ((cfg.larp_exe_valid() && cfg.game_dir_valid()) || ui.preview_launch_ready);
        #[cfg(not(test))]
        let can_launch = ui.running_pid.is_none() && cfg.larp_exe_valid() && cfg.game_dir_valid();
        let launch_hov = !modal_open && can_launch && ui.hover_action == Some(Action::Launch);
        let cta_font = (HEAD_FACE, px(17.5), 700);
        let cta_r = s(6.0);
        if ui.running_pid.is_some() {
            self.rounded_rect(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, TAB_ACTIVE, 0.96);
            self.rounded_outline(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, one, PINK, 0.65);
            self.text_center((launch_x0 + launch_x1) * 0.5, fmid, "GAME RUNNING…", cta_font, WHITE);
        } else if !can_launch {
            self.rounded_rect(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, PILL_BG, 0.92);
            self.rounded_outline(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, one, AMBER, 0.52);
            self.text_center((launch_x0 + launch_x1) * 0.5, fmid, "SET GAME FOLDER", cta_font, AMBER);
        } else {
            let (gl, gr) = if launch_hov { (PINK_HOVER, PINK) } else { (PINK, PINK_DEEP) };
            self.rounded_rect_grad_h(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, gl, gr, 1.0);
            self.rounded_outline(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, one, PINK_LIGHT, if launch_hov { 0.80 } else { 0.45 });
            self.text_center((launch_x0 + launch_x1) * 0.5, fmid, "LAUNCH HURRICANE", cta_font, SELECT_INK);
        }
        if can_launch && !modal_open {
            hits.push(HitRect {
                x0: launch_x0,
                y0: btn_y0,
                x1: launch_x1,
                y1: btn_y1,
                action: Action::Launch,
                row_idx: None,
            });
        }

        // ====================================================== 6. Scrollable Pop-Out Picker Overlay
        if let Some(picker) = ui.picker
            && let Some(meta) = picker_meta(picker.row_id, cfg, hw)
        {
            hits.clear();
            self.paint_picker_modal(picker, &meta, ui, k, &mut hits);
        } else if ui.update_popup_open
            && let crate::updater::UpdateState::Available(ref rel) = ui.update_state
        {
            hits.clear();
            self.paint_update_modal(rel, ui, k, &mut hits);
        }

        hits
    }

    fn paint_picker_modal(&mut self, picker: PickerState, meta: &PickerMeta, ui: &UiState, k: f32, hits: &mut Vec<HitRect>) {
        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);

        // Deep obsidian backdrop scrim behind modal
        self.fill(0.0, 0.0, fw, fh, (0x08, 0x03, 0x10), 0.78);

        let total = meta.options.len();
        let vis_count = total.clamp(1, PICKER_VISIBLE_ROWS);
        let need_scroll = total > PICKER_VISIBLE_ROWS;

        let mw = s(640.0).min(fw - s(48.0));
        let mhdr_h = s(56.0);
        let item_h = s(40.0);
        let mfoot_h = s(48.0);
        let mh = (mhdr_h + vis_count as f32 * item_h + mfoot_h).min(fh - s(48.0));
        let mx0 = ((fw - mw) * 0.5).floor();
        let my0 = ((fh - mh) * 0.5).floor();
        let mx1 = mx0 + mw;
        let my1 = my0 + mh;

        // Soft drop shadow + Obsidian Studio modal body with coral-pink top stripe
        self.fill(mx0 + s(7.0), my0 + s(9.0), mx1 + s(7.0), my1 + s(9.0), (0x05, 0x01, 0x0A), 0.65);
        self.fill(mx0, my0, mx1, my1, MODAL_BG, 0.98);
        self.stroke_rect(mx0, my0, mx1, my1, one, PINK, 0.40);
        self.fill(mx0, my0, mx1, my0 + s(3.2).max(2.0), PINK, 1.0);

        // Modal Header
        self.fill_grad_y(mx0 + one, my0 + s(3.2).max(2.0), mx1 - one, my0 + mhdr_h, BAR_TOP, BAR_BOT, 0.98);
        self.fill(mx0 + one, my0 + mhdr_h - one, mx1 - one, my0 + mhdr_h, WHITE, 0.12);

        let close_w = s(66.0);
        let close_h = s(24.0);
        let close_x1 = mx1 - s(14.0);
        let close_x0 = close_x1 - close_w;
        let close_y0 = my0 + s(16.0);
        let close_y1 = close_y0 + close_h;
        let close_hov = ui.hover_action == Some(Action::ClosePicker);
        self.rounded_rect(close_x0, close_y0, close_x1, close_y1, s(4.5), if close_hov { TAB_ACTIVE } else { PILL_BG }, 0.98);
        self.rounded_outline(close_x0, close_y0, close_x1, close_y1, s(4.5), one, if close_hov { PINK } else { WHITE }, if close_hov { 0.85 } else { 0.30 });
        self.text_center((close_x0 + close_x1) * 0.5, (close_y0 + close_y1) * 0.5, "ESC · ×", (HEAD_FACE, px(12.0), 700), if close_hov { PINK } else { WHITE });
        hits.push(HitRect {
            x0: close_x0,
            y0: close_y0,
            x1: close_x1,
            y1: close_y1,
            action: Action::ClosePicker,
            row_idx: None,
        });

        let counter_txt = format!("{:02} / {:02}", (picker.focused + 1).min(total), total);
        let counter_font = (HEAD_FACE, px(14.5), 700);
        let counter_w = self.width(&counter_txt, counter_font);
        let counter_x1 = close_x0 - s(14.0);
        self.text_right(counter_x1, my0 + s(23.0), &counter_txt, counter_font, PINK);

        let title_room = (counter_x1 - counter_w - mx0 - s(30.0)).max(s(100.0));
        let title_fit = self.fitted(&meta.title, (HEAD_FACE, px(18.5), 700), title_room);
        self.text(mx0 + s(16.0), my0 + s(22.0), &title_fit, (HEAD_FACE, px(18.5), 700), WHITE);

        let sub_room = (close_x0 - mx0 - s(28.0)).max(s(100.0));
        let sub_fit = self.fitted(&meta.subtitle, (BODY_FACE, px(12.0), 400), sub_room);
        self.text(mx0 + s(16.0), my0 + s(42.0), &sub_fit, (BODY_FACE, px(12.0), 400), LILAC);

        // Scrollable Item Viewport
        let vp_y0 = my0 + mhdr_h;
        let vp_y1 = my1 - mfoot_h;
        let sb_w = if need_scroll { s(22.0) } else { 0.0 };
        let list_x0 = mx0 + one;
        let list_x1 = mx1 - one - sb_w;
        let eff_item_h = ((vp_y1 - vp_y0) / vis_count as f32).max(s(26.0));

        let lbl_font = (BODY_FACE, px(14.0), 400);
        let lbl_bold = (BODY_FACE, px(14.0), 600);
        let sub_font = (BODY_FACE, px(12.0), 400);
        let bdg_font = (HEAD_FACE, px(11.5), 700);

        let end_idx = (picker.scroll + vis_count).min(total);
        for (slot, idx) in (picker.scroll..end_idx).enumerate() {
            let opt = &meta.options[idx];
            let iy0 = vp_y0 + slot as f32 * eff_item_h;
            let iy1 = iy0 + eff_item_h;
            let imid = (iy0 + iy1) * 0.5;
            let focused = idx == picker.focused;
            let hovered = ui.hover_action == Some(Action::PickerPick(idx));

            if focused {
                self.fill_grad_h(list_x0, iy0, list_x1, iy1 - one, (ROW_SEL_L, 0.98), (ROW_SEL_R, 0.95));
                self.stroke_rect(list_x0, iy0, list_x1, iy1 - one, one, PINK, 0.52);
                self.fill(list_x0, iy0, list_x0 + s(4.0).max(2.5), iy1 - one, PINK, 1.0);
            } else if hovered {
                self.fill(list_x0, iy0, list_x1, iy1 - one, ROW_HOV, 0.90);
            } else if opt.is_current {
                self.fill(list_x0, iy0, list_x1, iy1 - one, PILL_BG, 0.55);
            }
            self.fill(list_x0, iy1 - one, list_x1, iy1, WHITE, 0.07);

            let dot_x = list_x0 + s(16.0);
            if opt.is_current {
                self.circle(dot_x, imid, s(3.8), PINK, 0.98);
            } else {
                self.circle(dot_x, imid, s(2.4), if focused { PINK_LIGHT } else { DIM }, 0.45);
            }

            let mut right_edge = list_x1 - s(14.0);
            if let Some(badge) = &opt.badge {
                let bw = self.width(badge, bdg_font) + s(16.0);
                let bh = s(19.0).min(eff_item_h - s(8.0));
                let bx0 = right_edge - bw;
                let by0 = imid - bh * 0.5;
                let (bbg, bfg) = if opt.badge_mint { (MINT_BG, MINT) } else { (WARN_BG, PINK) };
                self.rounded_rect(bx0, by0, right_edge, by0 + bh, s(4.0), bbg, 0.96);
                self.rounded_outline(bx0, by0, right_edge, by0 + bh, s(4.0), one, bfg, 0.58);
                self.text_center((bx0 + right_edge) * 0.5, imid, badge, bdg_font, bfg);
                right_edge = bx0 - s(10.0);
            }

            let lx = list_x0 + s(29.0);
            let rfont = if focused || opt.is_current { lbl_bold } else { lbl_font };
            let r_ink = if focused || opt.is_current { WHITE } else { BODY_TEXT };
            if let Some(sub) = &opt.sub {
                let avail = (right_edge - lx - s(14.0)).max(s(120.0));
                let lbl_nat = self.width(&opt.label, rfont);
                let lbl_budget = lbl_nat.min(avail * 0.56).max(s(100.0));
                let sub_budget = (avail - lbl_budget).max(s(70.0));
                let lbl_fit = self.fitted(&opt.label, rfont, lbl_budget);
                let sub_fit = self.fitted(sub, sub_font, sub_budget);
                self.text(lx, imid, &lbl_fit, rfont, r_ink);
                self.text_right(right_edge, imid, &sub_fit, sub_font, if focused { PINK_LIGHT } else { LILAC });
            } else {
                let lbl_fit = self.fitted(&opt.label, rfont, (right_edge - lx).max(s(80.0)));
                self.text(lx, imid, &lbl_fit, rfont, r_ink);
            }

            hits.push(HitRect {
                x0: list_x0,
                y0: iy0,
                x1: list_x1,
                y1: iy1,
                action: Action::PickerPick(idx),
                row_idx: None,
            });
        }

        // Custom Proportional Scrollbar
        if need_scroll {
            let sx0 = list_x1;
            let sx1 = mx1 - one;
            self.fill(sx0, vp_y0, sx1, vp_y1, RECESS_BG, 0.94);
            self.fill(sx0, vp_y0, sx0 + one, vp_y1, WHITE, 0.10);

            let btn_h = s(22.0);
            let up_hov = ui.hover_action == Some(Action::PickerScroll(-3));
            self.fill(sx0 + one, vp_y0, sx1, vp_y0 + btn_h, if up_hov { TAB_ACTIVE } else { PILL_BG }, 0.85);
            self.chevron_v((sx0 + sx1) * 0.5, vp_y0 + btn_h * 0.5, s(7.5), -1.0, if up_hov { PINK } else { LILAC }, 0.95);
            hits.push(HitRect {
                x0: sx0,
                y0: vp_y0,
                x1: sx1,
                y1: vp_y0 + btn_h,
                action: Action::PickerScroll(-3),
                row_idx: None,
            });

            let dn_hov = ui.hover_action == Some(Action::PickerScroll(3));
            self.fill(sx0 + one, vp_y1 - btn_h, sx1, vp_y1, if dn_hov { TAB_ACTIVE } else { PILL_BG }, 0.85);
            self.chevron_v((sx0 + sx1) * 0.5, vp_y1 - btn_h * 0.5, s(7.5), 1.0, if dn_hov { PINK } else { LILAC }, 0.95);
            hits.push(HitRect {
                x0: sx0,
                y0: vp_y1 - btn_h,
                x1: sx1,
                y1: vp_y1,
                action: Action::PickerScroll(3),
                row_idx: None,
            });

            let track_y0 = vp_y0 + btn_h + s(4.0);
            let track_y1 = vp_y1 - btn_h - s(4.0);
            let track_h = (track_y1 - track_y0).max(s(24.0));
            let thumb_h = (track_h * (vis_count as f32 / total as f32)).clamp(s(24.0), track_h);
            let max_scroll = total.saturating_sub(vis_count).max(1) as f32;
            let frac = (picker.scroll as f32 / max_scroll).clamp(0.0, 1.0);
            let thumb_y0 = track_y0 + (track_h - thumb_h) * frac;
            self.rounded_rect(sx0 + s(6.0), thumb_y0, sx1 - s(5.0), thumb_y0 + thumb_h, s(4.0), PINK, 0.88);

            let page = (PICKER_VISIBLE_ROWS as i32 - 1).max(1);
            if thumb_y0 > track_y0 + 1.0 {
                hits.push(HitRect { x0: sx0, y0: track_y0, x1: sx1, y1: thumb_y0, action: Action::PickerScroll(-page), row_idx: None });
            }
            if thumb_y0 + thumb_h < track_y1 - 1.0 {
                hits.push(HitRect { x0: sx0, y0: thumb_y0 + thumb_h, x1: sx1, y1: track_y1, action: Action::PickerScroll(page), row_idx: None });
            }
        }

        // Modal Footer
        let fy0 = vp_y1;
        let fmid = (fy0 + my1) * 0.5;
        self.fill(mx0 + one, fy0, mx1 - one, my1 - one, MODAL_FOOT, 0.98);
        self.fill(mx0 + one, fy0, mx1 - one, fy0 + one, WHITE, 0.12);

        let mut right_btn_x = mx1 - s(14.0);
        if let Some(confirm_lbl) = meta.confirm_label {
            let cw = s(142.0);
            let ch = s(28.0);
            let cx0 = right_btn_x - cw;
            let cy0 = fmid - ch * 0.5;
            let chov = ui.hover_action == Some(Action::PickerConfirm);
            self.rounded_rect_grad_h(cx0, cy0, right_btn_x, cy0 + ch, s(5.0), if chov { PINK_HOVER } else { PINK }, if chov { PINK } else { PINK_DEEP }, 1.0);
            self.rounded_outline(cx0, cy0, right_btn_x, cy0 + ch, s(5.0), one, PINK_LIGHT, 0.50);
            self.text_center((cx0 + right_btn_x) * 0.5, fmid, confirm_lbl, (HEAD_FACE, px(13.5), 700), SELECT_INK);
            hits.push(HitRect {
                x0: cx0,
                y0: cy0,
                x1: right_btn_x,
                y1: cy0 + ch,
                action: Action::PickerConfirm,
                row_idx: None,
            });
            right_btn_x = cx0 - s(12.0);
        }

        let hint = if need_scroll {
            "Mouse wheel or ↑/↓ to scroll · Click item to pick · Esc to close"
        } else {
            "Click an option or use ↑/↓ + Enter · Esc to close"
        };
        let hint_fit = self.fitted(hint, (BODY_FACE, px(12.0), 400), (right_btn_x - mx0 - s(24.0)).max(s(80.0)));
        self.text(mx0 + s(16.0), fmid, &hint_fit, (BODY_FACE, px(12.0), 400), DIM);

        hits.push(HitRect { x0: mx0, y0: my0, x1: mx1, y1: my1, action: Action::PickerScroll(0), row_idx: None });
        hits.push(HitRect { x0: 0.0, y0: 0.0, x1: fw, y1: fh, action: Action::ClosePicker, row_idx: None });
    }

    fn paint_update_modal(
        &mut self,
        rel: &crate::updater::ReleaseInfo,
        ui: &UiState,
        k: f32,
        hits: &mut Vec<HitRect>,
    ) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum NoteKind {
            Blank,
            Heading,
            Bullet,
            SubBullet,
            Body,
        }

        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);

        // Deep obsidian backdrop scrim
        self.fill(0.0, 0.0, fw, fh, (0x08, 0x03, 0x10), 0.78);

        let mw = s(700.0).min(fw - s(44.0));
        let mh = s(510.0).min(fh - s(44.0));
        let mx0 = ((fw - mw) * 0.5).floor();
        let my0 = ((fh - mh) * 0.5).floor();
        let mx1 = mx0 + mw;
        let my1 = my0 + mh;
        let mhdr_h = s(64.0);
        let mfoot_h = s(56.0);

        // Modal shadow + Obsidian-Plum body with bright MINT top accent stripe
        self.fill(mx0 + s(8.0), my0 + s(10.0), mx1 + s(8.0), my1 + s(10.0), (0x05, 0x01, 0x0A), 0.68);
        self.fill(mx0, my0, mx1, my1, MODAL_BG, 0.99);
        self.stroke_rect(mx0, my0, mx1, my1, one, MINT, 0.55);
        self.fill(mx0, my0, mx1, my0 + s(3.4).max(2.0), MINT, 1.0);

        // Header
        self.fill_grad_y(mx0 + one, my0 + s(3.4).max(2.0), mx1 - one, my0 + mhdr_h, BAR_TOP, BAR_BOT, 0.98);
        self.fill(mx0 + one, my0 + mhdr_h - one, mx1 - one, my0 + mhdr_h, WHITE, 0.14);

        let close_w = s(66.0);
        let close_h = s(24.0);
        let close_x1 = mx1 - s(16.0);
        let close_x0 = close_x1 - close_w;
        let close_y0 = my0 + s(16.0);
        let close_y1 = close_y0 + close_h;
        let close_hov = ui.hover_action == Some(Action::CloseUpdatePopup);
        self.rounded_rect(close_x0, close_y0, close_x1, close_y1, s(4.5), if close_hov { TAB_ACTIVE } else { PILL_BG }, 0.98);
        self.rounded_outline(close_x0, close_y0, close_x1, close_y1, s(4.5), one, if close_hov { PINK } else { WHITE }, if close_hov { 0.85 } else { 0.30 });
        self.text_center((close_x0 + close_x1) * 0.5, (close_y0 + close_y1) * 0.5, "ESC · ×", (HEAD_FACE, px(12.0), 700), if close_hov { PINK } else { WHITE });
        hits.push(HitRect {
            x0: close_x0,
            y0: close_y0,
            x1: close_x1,
            y1: close_y1,
            action: Action::CloseUpdatePopup,
            row_idx: None,
        });

        let title_font = (HEAD_FACE, px(20.0), 700);
        let title_x = mx0 + s(18.0);
        let title_y = my0 + s(24.0);
        self.circle(title_x + s(5.0), title_y, s(4.2), MINT, 0.98);
        let heading_txt = "UPDATE READY";
        self.text(title_x + s(16.0), title_y, heading_txt, title_font, WHITE);
        let heading_w = self.width(heading_txt, title_font);

        // Version transition pill (e.g. HURRICANE-V76 → HURRICANE-V77)
        let ver_txt = format!("{} → {}", BUILD_TAG.to_ascii_uppercase(), rel.tag.to_ascii_uppercase());
        let ver_font = (HEAD_FACE, px(12.5), 700);
        let ver_x0 = title_x + s(16.0) + heading_w + s(12.0);
        let ver_max_w = (close_x0 - ver_x0 - s(12.0)).max(s(80.0));
        let ver_fit = self.fitted(&ver_txt, ver_font, (ver_max_w - s(18.0)).max(s(40.0)));
        let ver_tw = self.width(&ver_fit, ver_font);
        let ver_x1 = (ver_x0 + ver_tw + s(18.0)).min(close_x0 - s(10.0));
        let ver_h = s(21.0);
        let ver_y0 = title_y - ver_h * 0.5;
        self.rounded_rect(ver_x0, ver_y0, ver_x1, ver_y0 + ver_h, s(4.5), MINT_BG, 0.98);
        self.rounded_outline(ver_x0, ver_y0, ver_x1, ver_y0 + ver_h, s(4.5), one, MINT, 0.65);
        self.text_center((ver_x0 + ver_x1) * 0.5, title_y, &ver_fit, ver_font, MINT);

        let size_txt = if rel.size_bytes > 0 {
            format!("{:.1} MB · ", rel.size_bytes as f64 / (1024.0 * 1024.0))
        } else {
            String::new()
        };
        let sub_txt = format!("{size_txt}Saves, mods, shader cache & settings stay untouched");
        let sub_room = (close_x0 - mx0 - s(30.0)).max(s(120.0));
        let sub_fit = self.fitted(&sub_txt, (BODY_FACE, px(12.0), 400), sub_room);
        self.text(mx0 + s(18.0), my0 + s(46.0), &sub_fit, (BODY_FACE, px(12.0), 400), LILAC);

        // Scrollable Patch Notes Viewport
        let pad_x = s(16.0);
        let pad_y = s(12.0);
        let box_x0 = mx0 + pad_x;
        let box_y0 = my0 + mhdr_h + pad_y;
        let box_x1 = mx1 - pad_x;
        let box_y1 = my1 - mfoot_h - pad_y;
        self.rounded_rect(box_x0, box_y0, box_x1, box_y1, s(6.0), RECESS_BG, 0.95);
        self.rounded_outline(box_x0, box_y0, box_x1, box_y1, s(6.0), one, WHITE, 0.12);

        // Pre-wrap patch notes into renderable visual lines
        let head_f = (HEAD_FACE, px(15.0), 700);
        let bullet_f = (BODY_FACE, px(13.2), 600);
        let sub_f = (BODY_FACE, px(12.4), 400);
        let body_f = (BODY_FACE, px(13.0), 400);
        let sb_w = s(22.0);
        let text_room = (box_x1 - box_x0 - sb_w - s(32.0)).max(s(160.0));

        let mut visual_lines: Vec<(NoteKind, bool, String)> = Vec::new();
        for raw_line in rel.notes.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                if visual_lines.last().is_some_and(|(k, _, _)| *k != NoteKind::Blank) {
                    visual_lines.push((NoteKind::Blank, false, String::new()));
                }
                continue;
            }
            if let Some(h) = trimmed.strip_prefix('§') {
                for (idx, seg) in self.wrap(h.trim(), head_f, text_room).into_iter().enumerate() {
                    visual_lines.push((NoteKind::Heading, idx == 0, seg));
                }
            } else if let Some(sb) = raw_line.strip_prefix("  · ") {
                for (idx, seg) in self.wrap(sb.trim(), sub_f, (text_room - s(24.0)).max(s(120.0))).into_iter().enumerate() {
                    visual_lines.push((NoteKind::SubBullet, idx == 0, seg));
                }
            } else if let Some(b) = trimmed.strip_prefix("• ") {
                for (idx, seg) in self.wrap(b.trim(), bullet_f, (text_room - s(16.0)).max(s(120.0))).into_iter().enumerate() {
                    visual_lines.push((NoteKind::Bullet, idx == 0, seg));
                }
            } else {
                for (idx, seg) in self.wrap(trimmed, body_f, text_room).into_iter().enumerate() {
                    visual_lines.push((NoteKind::Body, idx == 0, seg));
                }
            }
        }
        if visual_lines.is_empty() {
            visual_lines.push((
                NoteKind::Body,
                true,
                "A new Hurricane update is ready to download and install.".to_owned(),
            ));
        }

        let line_h = s(20.5).max(14.0);
        let inner_y0 = box_y0 + s(10.0);
        let inner_y1 = box_y1 - s(10.0);
        let vis_lines = (((inner_y1 - inner_y0) / line_h).floor() as usize).max(1);
        let total_lines = visual_lines.len();
        let max_scroll = total_lines.saturating_sub(vis_lines);
        self.update_popup_max_scroll = max_scroll;
        let need_scroll = total_lines > vis_lines;
        let scroll = ui.update_popup_scroll.min(max_scroll);

        let text_x = box_x0 + s(14.0);
        let end_idx = (scroll + vis_lines).min(total_lines);
        for (slot, idx) in (scroll..end_idx).enumerate() {
            let (kind, first_wrap, ref line) = visual_lines[idx];
            let ly = inner_y0 + (slot as f32 + 0.5) * line_h;
            match kind {
                NoteKind::Blank => {}
                NoteKind::Heading => {
                    if first_wrap {
                        self.fill(text_x, ly - s(6.5), text_x + s(3.0).max(2.0), ly + s(6.5), PINK, 0.95);
                    }
                    self.text(text_x + s(9.0), ly, line, head_f, PINK_LIGHT);
                }
                NoteKind::Bullet => {
                    if first_wrap {
                        self.circle(text_x + s(4.5), ly, s(2.6), MINT, 0.95);
                    }
                    self.text(text_x + s(14.0), ly, line, bullet_f, WHITE);
                }
                NoteKind::SubBullet => {
                    if first_wrap {
                        self.circle(text_x + s(17.5), ly, s(1.8), LILAC, 0.78);
                    }
                    self.text(text_x + s(25.0), ly, line, sub_f, LILAC);
                }
                NoteKind::Body => {
                    self.text(text_x, ly, line, body_f, BODY_TEXT);
                }
            }
        }

        // Proportional Scrollbar inside Patch Notes box
        if need_scroll {
            let sx0 = box_x1 - sb_w;
            let sx1 = box_x1 - one;
            let sy0 = box_y0 + one;
            let sy1 = box_y1 - one;
            self.fill(sx0, sy0, sx0 + one, sy1, WHITE, 0.10);

            let btn_h = s(22.0);
            let up_hov = ui.hover_action == Some(Action::UpdatePopupScroll(-3));
            self.fill(sx0 + one, sy0, sx1, sy0 + btn_h, if up_hov { TAB_ACTIVE } else { PILL_BG }, 0.85);
            self.chevron_v((sx0 + sx1) * 0.5, sy0 + btn_h * 0.5, s(7.5), -1.0, if up_hov { MINT } else { LILAC }, 0.95);
            hits.push(HitRect {
                x0: sx0,
                y0: sy0,
                x1: sx1,
                y1: sy0 + btn_h,
                action: Action::UpdatePopupScroll(-3),
                row_idx: None,
            });

            let dn_hov = ui.hover_action == Some(Action::UpdatePopupScroll(3));
            self.fill(sx0 + one, sy1 - btn_h, sx1, sy1, if dn_hov { TAB_ACTIVE } else { PILL_BG }, 0.85);
            self.chevron_v((sx0 + sx1) * 0.5, sy1 - btn_h * 0.5, s(7.5), 1.0, if dn_hov { MINT } else { LILAC }, 0.95);
            hits.push(HitRect {
                x0: sx0,
                y0: sy1 - btn_h,
                x1: sx1,
                y1: sy1,
                action: Action::UpdatePopupScroll(3),
                row_idx: None,
            });

            let track_y0 = sy0 + btn_h + s(4.0);
            let track_y1 = sy1 - btn_h - s(4.0);
            let track_h = (track_y1 - track_y0).max(s(24.0));
            let thumb_h = (track_h * (vis_lines as f32 / total_lines as f32)).clamp(s(24.0), track_h);
            let frac = (scroll as f32 / max_scroll.max(1) as f32).clamp(0.0, 1.0);
            let thumb_y0 = track_y0 + (track_h - thumb_h) * frac;
            self.rounded_rect(sx0 + s(6.0), thumb_y0, sx1 - s(5.0), thumb_y0 + thumb_h, s(4.0), MINT, 0.86);

            let page = (vis_lines as i32 - 2).max(1);
            if thumb_y0 > track_y0 + 1.0 {
                hits.push(HitRect { x0: sx0, y0: track_y0, x1: sx1, y1: thumb_y0, action: Action::UpdatePopupScroll(-page), row_idx: None });
            }
            if thumb_y0 + thumb_h < track_y1 - 1.0 {
                hits.push(HitRect { x0: sx0, y0: thumb_y0 + thumb_h, x1: sx1, y1: track_y1, action: Action::UpdatePopupScroll(page), row_idx: None });
            }
        }

        // Modal Footer
        let fy0 = my1 - mfoot_h;
        let fmid = (fy0 + my1) * 0.5;
        self.fill(mx0 + one, fy0, mx1 - one, my1 - one, MODAL_FOOT, 0.98);
        self.fill(mx0 + one, fy0, mx1 - one, fy0 + one, WHITE, 0.12);

        let btn_h = s(32.0);
        let btn_y0 = fmid - btn_h * 0.5;
        let btn_y1 = btn_y0 + btn_h;
        let btn_font = (HEAD_FACE, px(13.5), 700);
        let mut rx = mx1 - s(16.0);

        // Primary CTA: UPDATE NOW (bright mint gradient)
        let upd_w = s(142.0);
        let upd_x0 = rx - upd_w;
        let upd_hov = ui.hover_action == Some(Action::InstallUpdate);
        let mint_hi: Rgb = (0xA8, 0xF7, 0xCC);
        let mint_deep: Rgb = (0x56, 0xC9, 0x90);
        self.rounded_rect_grad_h(
            upd_x0,
            btn_y0,
            rx,
            btn_y1,
            s(5.5),
            if upd_hov { mint_hi } else { MINT },
            if upd_hov { MINT } else { mint_deep },
            1.0,
        );
        self.rounded_outline(upd_x0, btn_y0, rx, btn_y1, s(5.5), one, WHITE, 0.42);
        self.text_center((upd_x0 + rx) * 0.5, fmid, "UPDATE NOW", btn_font, SELECT_INK);
        hits.push(HitRect {
            x0: upd_x0,
            y0: btn_y0,
            x1: rx,
            y1: btn_y1,
            action: Action::InstallUpdate,
            row_idx: None,
        });
        rx = upd_x0 - s(10.0);

        // Secondary: GITHUB release notes page
        let gh_w = s(92.0);
        let gh_x0 = rx - gh_w;
        let gh_hov = ui.hover_action == Some(Action::OpenReleasePage);
        self.rounded_rect(gh_x0, btn_y0, rx, btn_y1, s(5.5), if gh_hov { TAB_ACTIVE } else { PILL_BG }, 0.96);
        self.rounded_outline(gh_x0, btn_y0, rx, btn_y1, s(5.5), one, if gh_hov { PINK } else { WHITE }, if gh_hov { 0.80 } else { 0.28 });
        self.text_center((gh_x0 + rx) * 0.5, fmid, "GITHUB", btn_font, if gh_hov { WHITE } else { BODY_TEXT });
        hits.push(HitRect {
            x0: gh_x0,
            y0: btn_y0,
            x1: rx,
            y1: btn_y1,
            action: Action::OpenReleasePage,
            row_idx: None,
        });
        rx = gh_x0 - s(10.0);

        // Dismiss: LATER
        let lat_w = s(84.0);
        let lat_x0 = rx - lat_w;
        let lat_hov = ui.hover_action == Some(Action::CloseUpdatePopup);
        self.rounded_rect(lat_x0, btn_y0, rx, btn_y1, s(5.5), if lat_hov { TAB_ACTIVE } else { PILL_BG }, 0.94);
        self.rounded_outline(lat_x0, btn_y0, rx, btn_y1, s(5.5), one, if lat_hov { PINK } else { WHITE }, if lat_hov { 0.75 } else { 0.24 });
        self.text_center((lat_x0 + rx) * 0.5, fmid, "LATER", btn_font, if lat_hov { WHITE } else { LILAC });
        hits.push(HitRect {
            x0: lat_x0,
            y0: btn_y0,
            x1: rx,
            y1: btn_y1,
            action: Action::CloseUpdatePopup,
            row_idx: None,
        });

        let hint = if need_scroll {
            "Scroll or ↑/↓ for patch notes · Enter to update"
        } else {
            "Press Enter to update now · Esc for later"
        };
        let hint_fit = self.fitted(hint, (BODY_FACE, px(12.0), 400), (lat_x0 - mx0 - s(24.0)).max(s(80.0)));
        self.text(mx0 + s(16.0), fmid, &hint_fit, (BODY_FACE, px(12.0), 400), DIM);

        hits.push(HitRect { x0: mx0, y0: my0, x1: mx1, y1: my1, action: Action::UpdatePopupScroll(0), row_idx: None });
        hits.push(HitRect { x0: 0.0, y0: 0.0, x1: fw, y1: fh, action: Action::CloseUpdatePopup, row_idx: None });
    }

    #[cfg(test)]
    fn write_ppm(&mut self, path: &std::path::Path) {
        let (w, h) = (self.w as usize, self.h as usize);
        let px = self.px();
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        out.reserve(w * h * 3);
        for i in 0..(w * h) {
            let p = i * 4;
            out.push(px[p + 2]);
            out.push(px[p + 1]);
            out.push(px[p]);
        }
        let _ = std::fs::write(path, out);
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            for f in self.fonts.values() {
                DeleteObject(*f);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let f = |u: u8, v: u8| (u as f32 + (v as f32 - u as f32) * t).round().clamp(0.0, 255.0) as u8;
    (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
}

fn blend_px(dst: &mut [u8], (r, g, b): Rgb, a: f32) {
    let a = a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    dst[0] = (b as f32 * a + dst[0] as f32 * inv).round() as u8;
    dst[1] = (g as f32 * a + dst[1] as f32 * inv).round() as u8;
    dst[2] = (r as f32 * a + dst[2] as f32 * inv).round() as u8;
    dst[3] = 255;
}

fn quad_bezier((x0, y0): (f32, f32), (cx, cy): (f32, f32), (x1, y1): (f32, f32), t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    (u * u * x0 + 2.0 * u * t * cx + t * t * x1, u * u * y0 + 2.0 * u * t * cy + t * t * y1)
}

#[allow(clippy::too_many_arguments)]
fn stamp_segment(mask: &mut [u8], mw: usize, mh: usize, ox: f32, oy: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32), r0: f32, r1: f32) {
    let (ax, ay, bx, by) = (ax - ox, ay - oy, bx - ox, by - oy);
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = (dx * dx + dy * dy).max(1e-6);
    let rmax = r0.max(r1) + 1.2;
    let ix0 = ((ax.min(bx) - rmax).floor() as i32).max(0) as usize;
    let iy0 = ((ay.min(by) - rmax).floor() as i32).max(0) as usize;
    let ix1 = ((ax.max(bx) + rmax).ceil() as i32).min(mw as i32).max(0) as usize;
    let iy1 = ((ay.max(by) + rmax).ceil() as i32).min(mh as i32).max(0) as usize;
    for y in iy0..iy1 {
        let py = y as f32 + 0.5;
        let row = y * mw;
        for x in ix0..ix1 {
            let pxc = x as f32 + 0.5;
            let s = (((pxc - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            let r = r0 + (r1 - r0) * s;
            let d = ((pxc - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r;
            let cov = ((0.5 - d).clamp(0.0, 1.0) * 255.0).round() as u8;
            if cov > mask[row + x] {
                mask[row + x] = cov;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stamp_palm(
    mask: &mut [u8],
    mw: usize,
    mh: usize,
    ox: f32,
    oy: f32,
    k: f32,
    base: (f32, f32),
    ctrl: (f32, f32),
    crown: (f32, f32),
    r_base: f32,
    r_top: f32,
    frond_scale: f32,
    seed: f32,
) {
    let p0 = (base.0 * k, base.1 * k);
    let pc = (ctrl.0 * k, ctrl.1 * k);
    let p1 = (crown.0 * k, crown.1 * k);
    let steps = 18;
    let mut prev = p0;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let cur = quad_bezier(p0, pc, p1, t);
        let r0 = (r_base + (r_top - r_base) * ((i - 1) as f32 / steps as f32)) * k;
        let r1 = (r_base + (r_top - r_base) * t) * k;
        stamp_segment(mask, mw, mh, ox, oy, prev, cur, r0, r1);
        prev = cur;
    }
    stamp_segment(mask, mw, mh, ox, oy, p1, (p1.0, p1.1 + 3.0 * k), r_top * 1.4 * k, r_top * 1.2 * k);

    let fronds: [(f32, f32, f32, f32); 12] = [
        (-2.85, 0.92, 0.58, 1.0),
        (-2.45, 1.05, 0.44, 1.0),
        (-2.05, 0.98, 0.30, 1.0),
        (-1.68, 0.86, 0.20, 0.9),
        (-1.32, 0.84, 0.22, -0.9),
        (-0.94, 0.98, 0.34, -1.0),
        (-0.56, 1.06, 0.48, -1.0),
        (-0.20, 0.94, 0.62, -1.0),
        (0.18, 0.78, 0.66, -1.0),
        (2.92, 0.76, 0.64, 1.0),
        (-2.68, 0.72, 0.34, 1.0),
        (-0.38, 0.74, 0.38, -1.0),
    ];
    for (idx, &(ang, len_f, droop_f, side_bias)) in fronds.iter().enumerate() {
        let a = ang + ((idx as f32 * 1.7 + seed).sin()) * 0.08;
        let len = frond_scale * len_f * k;
        let (dx, dy) = (a.cos(), a.sin());
        let mid_pt = (p1.0 + dx * len * 0.54, p1.1 + dy * len * 0.54 - frond_scale * 0.14 * k);
        let end_pt = (p1.0 + dx * len, p1.1 + dy * len + frond_scale * droop_f * 0.52 * k);
        let fsteps = 12;
        let mut fprev = p1;
        for st in 1..=fsteps {
            let t = st as f32 / fsteps as f32;
            let fcur = quad_bezier(p1, mid_pt, end_pt, t);
            let r0 = (2.6 * (1.0 - 0.82 * ((st - 1) as f32 / fsteps as f32)) * k).max(0.7);
            let r1 = (2.6 * (1.0 - 0.82 * t) * k).max(0.5);
            stamp_segment(mask, mw, mh, ox, oy, fprev, fcur, r0, r1);
            if st >= 2 && st <= fsteps - 1 {
                let env = (t * std::f32::consts::PI).sin().powf(0.75);
                let leaf_len = frond_scale * 0.30 * env * k;
                let (tx, ty) = (fcur.0 - fprev.0, fcur.1 - fprev.1);
                let tl = (tx * tx + ty * ty).sqrt().max(1e-4);
                let (ux, uy) = (tx / tl, ty / tl);
                let lx = ux * 0.42 + side_bias * 0.14;
                let ly = (uy * 0.25 + 0.92).max(0.55);
                let ll = (lx * lx + ly * ly).sqrt().max(1e-4);
                let tip = (fcur.0 + (lx / ll) * leaf_len, fcur.1 + (ly / ll) * leaf_len);
                let mid_l = ((fcur.0 + tip.0) * 0.5 + ux * leaf_len * 0.12, (fcur.1 + tip.1) * 0.5 - leaf_len * 0.08);
                let lr = (2.1 * env * k).max(0.8);
                stamp_segment(mask, mw, mh, ox, oy, fcur, mid_l, lr, lr * 0.65);
                stamp_segment(mask, mw, mh, ox, oy, mid_l, tip, lr * 0.65, 0.45);
            }
            fprev = fcur;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ArchivedBuild, ModEntry};
    use crate::hw::GpuVendor;
    use std::path::PathBuf;

    #[test]
    fn renders_launcher_preview_cleanly() {
        let hw = HardwareInfo {
            gpu_name: "NVIDIA GeForce RTX 4090".into(),
            vendor: GpuVendor::Nvidia,
            vram_mb: 24_564,
            cpu_threads: 20,
            ram_gb: 32,
            commit_gb: 80,
            monitor_w: 2560,
            monitor_h: 1440,
        };
        let fake_root = std::env::temp_dir().join(format!("hurricane_render_test_{}", std::process::id()));
        let mut cfg = LauncherConfig::load(fake_root, &hw);
        cfg.game_dir = r"C:\Games\HurricaneDemo\game".into();
        cfg.cache_pipelines_mb = 42;
        if cfg.mods.is_empty() {
            cfg.mods.push(ModEntry {
                name: "ExampleMod.asi".into(),
                path: PathBuf::from("mods/ExampleMod.asi"),
                enabled: true,
            });
            cfg.has_vice_hook = true;
        }
        if cfg.archived_builds.is_empty() {
            for i in 0..24 {
                cfg.archived_builds.push(ArchivedBuild {
                    name: format!("larp-hurricane.abc{i:05}.Hurricane-v{}.exe", 73 - i),
                    label: format!("Hurricane-v{} (abc{i:05})", 73 - i),
                    path: PathBuf::from("bin/larp-hurricane.exe"),
                    size_bytes: 22_302_720,
                    is_active: i == 0,
                });
            }
        }
        let mut ui = UiState::new(&cfg, &hw);
        ui.preview_launch_ready = true;
        ui.heap_status = HeapStatus::Ok(2048);
        ui.update_state = crate::updater::UpdateState::Available(crate::updater::ReleaseInfo {
            tag: "Hurricane-v77".into(),
            asset_name: "Hurricane-v77-portable-x86_64-v3.zip".into(),
            download_url: "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v77/Hurricane-v77-portable-x86_64-v3.zip".into(),
            size_bytes: 138_412_032,
            html_url: "https://github.com/Kham-Dev/Hurricane/releases/tag/Hurricane-v77".into(),
            notes: "§What's New in Hurricane-v77\n• Heavy-Action Smoke & Fire Plume Pop-in Fix (CS_Visibility Wave32 LanePairs).\n  · Eliminates giant black smoke pop-ins during 3+ vehicle explosions on NVIDIA.\n• Native Full-Resolution Crispness when Upscaler = Off (#5288 + Auto 1/1).\n• AMD First-Mission Driver-Crash & GPU-Hang Stability Suite (10 fixes).".into(),
        });
        ui.selected = 1;
        ui.status_text = format!("Ready — {BUILD_TAG} (-Kham-) · NVIDIA DLSS + Cool Thermal Defaults active");
        ui.status_is_error = false;

        // Verify vendor-adaptive UI: NVIDIA shows FG Backend, MFG Unlocker, Ray Reconstruction,
        // Reflex Sleep (and hides AMD Anti-Lag 2); AMD hides ALL NVIDIA rows & wording and shows
        // AMD Anti-Lag 2 instead.
        let nv_gfx = rows_for_tab(Tab::Graphics, &cfg, &hw);
        let nv_eng = rows_for_tab(Tab::Engine, &cfg, &hw);
        assert!(nv_gfx.iter().any(|r| r.id == RowId::FgBackend));
        assert!(nv_gfx.iter().any(|r| r.id == RowId::MfgUnlocker));
        assert!(nv_gfx.iter().any(|r| r.id == RowId::RayReconstruction));
        assert!(nv_eng.iter().any(|r| r.id == RowId::ReflexSleep));
        assert!(!nv_eng.iter().any(|r| r.id == RowId::AntiLag2));

        let amd_hw = HardwareInfo {
            gpu_name: "AMD Radeon RX 9060 XT".into(),
            vendor: crate::hw::GpuVendor::Amd,
            vram_mb: 16_191,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 64,
            monitor_w: 1920,
            monitor_h: 1080,
        };
        let amd_ui = UiState::new(&cfg, &amd_hw);
        assert_eq!(amd_ui.heap_status, HeapStatus::NotNvidia);
        assert_eq!(amd_ui.heap_status.pill_text(amd_hw.vendor), "AMD FSR + ANTI-LAG 2");
        assert!(!amd_ui.status_text.to_ascii_lowercase().contains("nvidia"));

        for adv_mode in [false, true] {
            let mut amd_cfg = cfg.clone();
            amd_cfg.advanced_info = adv_mode;
            amd_cfg.upscaler = "fsr".into();
            amd_cfg.frame_generation = "2x".into();
            let amd_gfx = rows_for_tab(Tab::Graphics, &amd_cfg, &amd_hw);
            let amd_eng = rows_for_tab(Tab::Engine, &amd_cfg, &amd_hw);
            assert!(!amd_gfx.iter().any(|r| r.id == RowId::FgBackend));
            assert!(!amd_gfx.iter().any(|r| r.id == RowId::MfgUnlocker));
            assert!(!amd_gfx.iter().any(|r| r.id == RowId::RayReconstruction));
            assert!(!amd_eng.iter().any(|r| r.id == RowId::ReflexSleep));
            assert!(amd_eng.iter().any(|r| r.id == RowId::AntiLag2));

            for tab in [Tab::Play, Tab::Graphics, Tab::Engine, Tab::Builds, Tab::Mods] {
                for row in rows_for_tab(tab, &amd_cfg, &amd_hw) {
                    let blob = format!(
                        "{} | {} | {} | {}",
                        row.label,
                        row.desc_title,
                        row.desc_body,
                        row.impact.as_ref().map(|(s, _)| s.as_str()).unwrap_or("")
                    )
                    .to_ascii_lowercase();
                    for banned in ["nvidia", "reflex", "dlss", "dlaa", "nvapi", "nv heap", "streamline", "nvenc", "rtx"] {
                        assert!(
                            !blob.contains(banned),
                            "AMD tab {tab:?} (adv={adv_mode}) row {:?} leaked '{banned}': {blob}",
                            row.id
                        );
                    }
                }
            }
        }

        // Verify pop-out picker metadata & scrolling math
        let bmeta = picker_meta(RowId::SelectArchivedBuild, &cfg, &hw).expect("builds picker");
        assert!(!bmeta.options.is_empty());
        assert_eq!(bmeta.confirm_label, Some("ACTIVATE BUILD"));
        let mut pst = PickerState::new(RowId::SelectArchivedBuild, 0, bmeta.options.len());
        pst.move_focus(12, bmeta.options.len());
        assert!(pst.scroll > 0 || bmeta.options.len() <= PICKER_VISIBLE_ROWS);

        let mut canvas = Canvas::new(BASE_W, BASE_H).expect("DIB canvas");
        let hits = canvas.paint(&cfg, &hw, &ui);
        assert!(hits.len() >= 10, "expected interactive hit regions, got {}", hits.len());

        if let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") {
            let dir = std::path::Path::new(&dir);
            let _ = std::fs::create_dir_all(dir);

            ui.tab = Tab::Play;
            ui.selected = 1;
            ui.picker = None;
            cfg.advanced_info = false;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_play_v71.ppm"));

            ui.tab = Tab::Graphics;
            ui.selected = 2; // Frame-Rate Cap with thermal impact bar
            ui.picker = None;
            cfg.advanced_info = false;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_graphics_v71.ppm"));

            ui.tab = Tab::Graphics;
            ui.selected = 4; // Upscaler Quality (Native AA warning)
            cfg.upscaler_mode = "native".into();
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_graphics_warn_v71.ppm"));
            cfg.upscaler_mode = "quality".into();

            ui.tab = Tab::Engine;
            ui.selected = 0; // Shader Compile CPU Load (Cool & Balanced)
            cfg.advanced_info = false;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_engine_v71.ppm"));

            cfg.advanced_info = true;
            ui.selected = 2; // Direct GPU Memory Transfer in Advanced Technical Info mode
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_engine_adv_v71.ppm"));
            cfg.advanced_info = false;

            ui.tab = Tab::Builds;
            ui.selected = 0;
            ui.picker = None;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_builds_v71.ppm"));

            ui.tab = Tab::Credits;
            ui.selected = 2; // Core GPU, Shaders & Stability (largest 28-name list)
            ui.picker = None;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_credits_v71.ppm"));

            ui.tab = Tab::Credits;
            ui.selected = 1; // Upstream Foundations
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_credits_foundations_v71.ppm"));

            ui.tab = Tab::Builds;
            ui.selected = 0;
            ui.picker = Some(PickerState::new(RowId::SelectArchivedBuild, cfg.selected_build, bmeta.options.len()));
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_builds_picker_v71.ppm"));

            ui.tab = Tab::Graphics;
            ui.selected = 0;
            let rmeta = picker_meta(RowId::Resolution, &cfg, &hw).expect("res picker");
            ui.picker = Some(PickerState::new(RowId::Resolution, rmeta.current, rmeta.options.len()));
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_res_picker_v71.ppm"));
            ui.picker = None;
        }

        // Verify resizing across DPI scales and aspect ratios stays in bounds.
        for &(w, h) in &[(760u32, 480u32), (1160, 700), (1450, 875), (1600, 900)] {
            let mut resized = Canvas::new(w, h).expect("resized DIB canvas");
            assert_eq!(resized.size(), (w, h));
            for tab in Tab::ALL {
                ui.tab = tab;
                ui.picker = None;
                let hits = resized.paint(&cfg, &hw, &ui);
                assert!(!hits.is_empty());
                for hit in &hits {
                    assert!(
                        hit.x0 >= 0.0 && hit.y0 >= 0.0 && hit.x1 <= w as f32 + 1.0 && hit.y1 <= h as f32 + 1.0,
                        "hit rect {hit:?} out of bounds for {w}x{h} tab={tab:?}"
                    );
                }
            }
            // Verify open picker modal hit rects stay strictly in bounds too.
            ui.tab = Tab::Builds;
            ui.picker = Some(PickerState::new(RowId::SelectArchivedBuild, 0, bmeta.options.len()));
            let mhits = resized.paint(&cfg, &hw, &ui);
            assert!(mhits.iter().any(|h| h.action == Action::ClosePicker));
            assert!(mhits.iter().any(|h| matches!(h.action, Action::PickerPick(_))));
            for hit in &mhits {
                assert!(
                    hit.x0 >= 0.0 && hit.y0 >= 0.0 && hit.x1 <= w as f32 + 1.0 && hit.y1 <= h as f32 + 1.0,
                    "modal hit rect {hit:?} out of bounds for {w}x{h}"
                );
            }
            // Verify Update Ready patch-notes modal hit rects stay strictly in bounds too.
            ui.picker = None;
            ui.update_popup_open = true;
            ui.update_popup_scroll = 0;
            let uhits = resized.paint(&cfg, &hw, &ui);
            assert!(uhits.iter().any(|h| h.action == Action::InstallUpdate));
            assert!(uhits.iter().any(|h| h.action == Action::OpenReleasePage));
            assert!(uhits.iter().any(|h| h.action == Action::CloseUpdatePopup));
            for hit in &uhits {
                assert!(
                    hit.x0 >= 0.0 && hit.y0 >= 0.0 && hit.x1 <= w as f32 + 1.0 && hit.y1 <= h as f32 + 1.0,
                    "update modal hit rect {hit:?} out of bounds for {w}x{h}"
                );
            }
            ui.update_popup_open = false;
        }

        // Verify AMD FSR Upscaler Quality picker exposes all 6 modes including Ultra Quality & Native AA with 16px-grid sizes.
        let amd_hw = HardwareInfo {
            gpu_name: "AMD Radeon RX 9060 XT".into(),
            vendor: crate::hw::GpuVendor::Amd,
            vram_mb: 16_191,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 64,
            monitor_w: 1920,
            monitor_h: 1080,
        };
        let mut amd_cfg = LauncherConfig::load(std::env::temp_dir().join("hurricane-amd-uq-test"), &amd_hw);
        amd_cfg.resolution = "1920x1080".into();
        let uq_meta = picker_meta(RowId::UpscalerMode, &amd_cfg, &amd_hw).expect("AMD upscaler mode picker");
        assert_eq!(uq_meta.options.len(), 6);
        assert!(uq_meta.options.iter().any(|o| o.label.contains("Native AA") && o.label.contains("1920×1072")));
        assert!(uq_meta.options.iter().any(|o| o.label.contains("Ultra Quality") && o.label.contains("1472×832")));
        assert!(uq_meta.options.iter().any(|o| o.label.contains("Quality") && o.label.contains("1280×720")));

        // Verify PC Setup tab is strictly vendor-adaptive (zero NVIDIA strings on AMD) and renders 8 health checks.
        let amd_setup = rows_for_tab_full(
            Tab::Setup,
            &amd_cfg,
            &amd_hw,
            &crate::updater::UpdateState::Idle,
            HeapStatus::NotNvidia,
            &crate::setup::PcSetupReport::mock_clean(),
        );
        assert_eq!(amd_setup.len(), 8);
        for row in &amd_setup {
            assert!(!row.label.to_ascii_lowercase().contains("nvidia"), "AMD PC Setup leaked NVIDIA label: {}", row.label);
            assert!(!row.desc_body.to_ascii_lowercase().contains("nvidia"), "AMD PC Setup leaked NVIDIA desc: {}", row.desc_body);
        }
    }
}
