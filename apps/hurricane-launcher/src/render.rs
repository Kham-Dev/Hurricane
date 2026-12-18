//! Hurricane Studio Obsidian-Plum desktop renderer for `Hurricane.exe`.
//! Double-buffered 32-bit GDI DIB section with exact `GetTextMetricsW`
//! cap-height centering, strict zero-overlap column width budgeting,
//! anti-aliased rounded studio cards/pills, and native scrollable pop-out pickers.

use std::collections::HashMap;
use std::ffi::c_void;

use crate::config::{BUILD_TAG, GraphicsMode, GraphicsPreset, LauncherConfig};
use crate::hw::{HardwareInfo, HeapStatus, ProfileChoice, compute_tuning};

pub const BASE_W: u32 = 1160;
pub const BASE_H: u32 = 700;

/// Maximum rows visible inside an open pop-out picker viewport at once.
pub const PICKER_VISIBLE_ROWS: usize = 9;

pub type Rgb = (u8, u8, u8);

// Unified HURRICANE | VICE Deep-Plum & Vice-Rose palette (matched pixel-for-pixel with F10 & F9).
const BAR_TOP: Rgb = (0x0B, 0x06, 0x11);
const BAR_BOT: Rgb = (0x0E, 0x08, 0x16);
const RAIL_BG: Rgb = (0x10, 0x0A, 0x19);
const FOOT_BG: Rgb = (0x0B, 0x06, 0x11);

const CARD_TOP: Rgb = (0x17, 0x0F, 0x23);
const CARD_BOT: Rgb = (0x14, 0x0C, 0x1E);
const ELEV_BG: Rgb = (0x20, 0x15, 0x30);
const RECESS_BG: Rgb = (0x0E, 0x08, 0x17);
const BORDER_SUBTLE: Rgb = (0x2B, 0x1D, 0x3E);
const BORDER_HOVER: Rgb = (0x4C, 0x2C, 0x66);
const TRACK_BG: Rgb = (0x24, 0x17, 0x36);
const PILL_BG: Rgb = (0x1E, 0x13, 0x2D);
const TAB_ACTIVE: Rgb = (0x27, 0x16, 0x39);

const FLUXER_L: Rgb = (0x21, 0x15, 0x3A);
const FLUXER_R: Rgb = (0x2C, 0x15, 0x36);
const FLUXER_RIM: Rgb = (0x68, 0x44, 0x8F);

const MODAL_BG: Rgb = (0x17, 0x0F, 0x23);
const MODAL_FOOT: Rgb = (0x0E, 0x08, 0x17);
const CALLOUT_BG: Rgb = (0x14, 0x0C, 0x20);

const ROW_SEL_L: Rgb = (0x34, 0x18, 0x44);
const ROW_SEL_R: Rgb = (0x20, 0x14, 0x30);
const ROW_HOV: Rgb = (0x1E, 0x13, 0x2D);
const SWITCH_OFF: Rgb = TRACK_BG;
const SELECT_INK: Rgb = (0x10, 0x06, 0x18);

const WHITE: Rgb = (0xF8, 0xF4, 0xFC);
const BODY_TEXT: Rgb = (0xE3, 0xD8, 0xEE);
const LILAC: Rgb = (0xB3, 0xA1, 0xC7);
const DIM: Rgb = (0x7E, 0x6B, 0x94);
const PINK: Rgb = (0xEC, 0x4B, 0x99);
const PINK_HOVER: Rgb = (0xFF, 0x6E, 0xB5);
const PEACH: Rgb = (0xFF, 0x8C, 0xC5);
const PEACH_HI: Rgb = (0xFF, 0xAF, 0xD7);
const PINK_LIGHT: Rgb = PEACH;
const MINT: Rgb = (0x34, 0xD3, 0x99);
const MINT_HI: Rgb = (0x6E, 0xE7, 0xB7);
const MINT_BG: Rgb = (0x11, 0x26, 0x1F);
const AMBER: Rgb = (0xF5, 0xB0, 0x41);
const AMBER_BG: Rgb = (0x24, 0x18, 0x1F);
const WARN_RED: Rgb = (0xF8, 0x71, 0x85);
const WARN_BG: Rgb = (0x2D, 0x13, 0x22);
const NEUTRAL_BG: Rgb = (0x1F, 0x15, 0x30);

const HEAD_FACE: &str = "Bahnschrift SemiBold Condensed";
const BODY_FACE: &str = "Segoe UI";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Play = 0,
    Graphics = 1,
    Setup = 2,
    Builds = 3,
    Mods = 4,
    Advanced = 5,
    Credits = 6,
}

impl Tab {
    pub const SIDEBAR_TABS: [Tab; 6] = [
        Tab::Play,
        Tab::Graphics,
        Tab::Mods,
        Tab::Builds,
        Tab::Setup,
        Tab::Advanced,
    ];
    pub const ALL: [Tab; 7] = [Tab::Play, Tab::Graphics, Tab::Setup, Tab::Builds, Tab::Mods, Tab::Advanced, Tab::Credits];

    pub fn visible_tabs(_advanced: bool) -> &'static [Tab] {
        &Self::SIDEBAR_TABS
    }

    pub fn label(self) -> &'static str {
        match self {
            Tab::Play => "Play",
            Tab::Graphics => "Graphics",
            Tab::Setup => "PC Setup",
            Tab::Builds => "Updates & Saves",
            Tab::Mods => "Mods",
            Tab::Advanced => "Advanced",
            Tab::Credits => "Credits",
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
    OpenMods,
    OpenRoot,
    ViewPlayLog,
    FixNvidiaHeap,
    RescanPcSetup,
    OpenPagefileSettings,
    FixPagefileAuto,
    FixHagsEnable,
    CleanShaderDefines,
    JumpToSetupRow(RowId),
    RefreshMods,
    InstallModFile,
    InstallCatalogMod(usize),
    FixMissingModDeps,
    UninstallMod(usize),
    RestoreTrueKeys,
    ListScroll(i32),
    CheckUpdates,
    InstallUpdate,
    OpenUpdateTab,
    CloseUpdatePopup,
    UpdatePopupScroll(i32),
    OpenReleasePage,
    OpenSupport,
    OpenHurricaneGitHub,
    OpenUpstreamGitHub,
    // HURRICANE | VICE unified redesign actions
    SetGraphicsMode(GraphicsMode),
    SetCustomTier(GraphicsPreset),
    CycleSetting(RowId, i32),
    AcceptModWarning,
    DeclineModWarning,
    ConfirmShaderWarning,
    CancelShaderWarning,
    OpenSetupGuide(RowId),
    CloseSetupGuide,
    OpenShaderCacheModal,
    CloseShaderCacheModal,
    ClearGameAndDriverCache,
    OpenShadersFolder,
    OpenWindowsPagefile,
    OpenWindowsGraphics,
    OpenGpuDriverPage,
    DisableAllMods,
    SetModFilter(crate::mods::ModBrowseFilter),
    FocusModSearch,
    ClearModSearch,
    RunModSearch,
    ModPagePrev,
    ModPageNext,
    DownloadRemoteMod(usize),
    ToggleInstalledMod(usize),
    InstallDetectedMod,
    DismissDetectedMod,
}

/// A graphics preset or shader-affecting change awaiting explicit user confirmation
/// before modifying settings on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingShaderChange {
    GraphicsMode(GraphicsMode),
    CustomTier(GraphicsPreset),
    ToggleDepthOfField { target_on: bool },
}

/// Active PC Setup "How to Fix" tutorial modal state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupGuideState {
    pub row_id: RowId,
    pub error_note: Option<String>,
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
    ModToggle { enabled: bool, missing_dep: Option<String>, uninstall_idx: usize },
    Info(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowId {
    GameDir,
    Console,
    ControlsMode,
    PerfOverlay,
    CaptureMode,
    AdvancedInfo,
    // Graphics (clean essential rows)
    Resolution,
    UltrawideVirtualHud,
    DisplayMode,
    FrameRate,
    Upscaler,
    UpscalerMode,
    FrameGeneration,
    DepthOfField,
    Hdr,
    // Advanced (only shown when Advanced Settings = On)
    HardwareProfile,
    PreloadThreads,
    ReflexSleep,
    AntiLag2,
    MfgUnlocker,
    RayReconstruction,
    AudioBuffer,
    AudioForceStereo,
    SkipIntro,
    ResetConsoleDefaults,
    ImportBuild,
    SelectArchivedBuild,
    DiagnosticsMode,
    DredMode,
    PgoGenMode,
    // Updates & Saves
    GitHubUpdate,
    SnatchSavesAuto,
    ImportSavesFolder,
    BackupSaves,
    SelectSaveBackup,
    ExportSaves,
    ClearCache,
    // Mods & Credits
    ModItem(usize),
    CatalogMod(usize),
    EmptyMods,
    CreditHurricane,
    CreditFoundations,
    CreditCoreGpu,
    CreditAmdLinux,
    CreditInputUi,
    CreditTesters,
    CreditSupportLink,
    CreditRepoLink,
    CreditUpstreamLink,
    // PC Setup
    SetupDriver,
    SetupPagefile,
    SetupVendorRuntime,
    SetupHags,
    SetupGameFiles,
    SetupShaders,
    SetupRemappers,
    SetupMemoryDisk,
    SetupGraphicsHealth,
    SetupControls,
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
    pub list_scroll: usize,
    pub hover_action: Option<Action>,
    pub hover_row: Option<usize>,
    pub picker: Option<PickerState>,
    pub update_popup_open: bool,
    pub update_popup_scroll: usize,
    pub pending_shader_warning: Option<PendingShaderChange>,
    pub setup_guide: Option<SetupGuideState>,
    pub shader_cache_modal_open: bool,
    pub heap_status: HeapStatus,
    pub setup_report: crate::setup::PcSetupReport,
    pub update_state: crate::updater::UpdateState,
    pub mod_catalog: Vec<crate::mods::CatalogMod>,
    pub mod_busy: Option<String>,
    pub mod_warning_accepted: bool,
    pub mod_filter: crate::mods::ModBrowseFilter,
    pub mod_search: String,
    pub mod_search_focused: bool,
    pub mod_remote: Vec<crate::mods::BrowseMod>,
    pub mod_remote_loading: bool,
    pub mod_remote_fetched: bool,
    pub mod_remote_error: Option<String>,
    pub mod_remote_page: u32,
    pub mod_thumbs: HashMap<String, crate::thumbs::ThumbImage>,
    pub mod_detected_download: Option<(String, std::path::PathBuf)>,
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
            (format!("Ready — {BUILD_TAG} · NVIDIA DLSS + Cool Thermal Defaults active"), false)
        } else if hw.vendor == crate::hw::GpuVendor::Amd {
            (format!("Ready — {BUILD_TAG} · AMD FSR 4 / 3.1 + Anti-Lag 2 active"), false)
        } else {
            (format!("Ready — {BUILD_TAG} · Universal Safe & Cool Defaults active"), false)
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
            list_scroll: 0,
            hover_action: None,
            hover_row: None,
            picker: None,
            update_popup_open: false,
            update_popup_scroll: 0,
            pending_shader_warning: None,
            setup_guide: None,
            shader_cache_modal_open: false,
            heap_status,
            setup_report,
            update_state: crate::updater::UpdateState::Idle,
            mod_catalog: crate::mods::builtin_catalog(),
            mod_busy: None,
            mod_warning_accepted: false,
            mod_filter: crate::mods::ModBrowseFilter::All,
            mod_search: String::new(),
            mod_search_focused: false,
            mod_remote: Vec::new(),
            mod_remote_loading: false,
            mod_remote_fetched: false,
            mod_remote_error: None,
            mod_remote_page: 1,
            mod_thumbs: HashMap::new(),
            mod_detected_download: None,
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
        os_disk_free_gb: 240,
        runtime_missing: Vec::new(),
        amd_antilag2_dll: false,
        truekeys_bundled_ok: false,
        truekeys_external_ok: false,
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
    let builtin = crate::mods::builtin_catalog();
    rows_for_tab_all(tab, cfg, hw, update_state, heap_status, setup, &builtin, None)
}

pub fn rows_for_tab_all(
    tab: Tab,
    cfg: &LauncherConfig,
    hw: &HardwareInfo,
    update_state: &crate::updater::UpdateState,
    heap_status: HeapStatus,
    setup: &crate::setup::PcSetupReport,
    mod_catalog: &[crate::mods::CatalogMod],
    mod_busy: Option<&str>,
) -> Vec<UiRow> {
    let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;
    let is_amd = hw.vendor == crate::hw::GpuVendor::Amd;
    let adv = cfg.advanced_info;
    match tab {
        Tab::Setup => build_setup_rows(cfg, hw, heap_status, setup),
        Tab::Play => vec![
            UiRow {
                id: RowId::GameDir,
                label: "Game Folder".into(),
                desc_title: "GAME FOLDER".into(),
                desc_body: "Folder containing game_scarlett_master.exe. Hurricane auto-detects it for you — click BROWSE only if you move your game files.".into(),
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
                label: "Graphics Quality".into(),
                desc_title: "GRAPHICS QUALITY PRESET".into(),
                desc_body: match cfg.graphics_preset {
                    GraphicsPreset::Potato => "Potato — maximum FPS for light GPUs & 8 GB cards: Series S base pool, low shadows/volumetrics, reduced draw distance, 50% traffic & crowds, and 1-level-down textures.".into(),
                    GraphicsPreset::Low => "Low (Xbox Series S) — authentic console standard with lighter VRAM & shader load for 8 GB cards and cooler temps. Safe RT & TAA defaults preserved.".into(),
                    GraphicsPreset::Medium => "Medium (Xbox Series X) — authentic Series X console standard with full 6236 MB stream pool and clean default lighting/shadows. Recommended balanced baseline.".into(),
                    GraphicsPreset::High => "High — enhanced PC quality over Series X: High shadows, GI, reflections, volumetrics, water reflections (1024×512), 1.5× draw & grass distance, 125% density. Safe RT & TAA kept.".into(),
                    GraphicsPreset::Ultra => "Ultra — maximum PC visual quality: Ultra world, lighting, shadows, water (2048×1024), 2× draw & grass distance, 150% density. Safe RT & TAA kept to prevent shadow block glitches.".into(),
                    GraphicsPreset::Custom => "Custom (F10) — individual engine overrides from F10 are active in data\\7952987A\\settings.ini and preserved on launch. Pick a preset or Reset in PC Setup to switch back cleanly.".into(),
                },
                impact: Some(match cfg.graphics_preset {
                    GraphicsPreset::Potato => ("POTATO · MAX FPS & MINIMUM VRAM".into(), ImpactLevel::Cool),
                    GraphicsPreset::Low => ("SERIES S STANDARD · LOWER VRAM & COOLER".into(), ImpactLevel::Cool),
                    GraphicsPreset::Medium => ("SERIES X CONSOLE STANDARD · BALANCED".into(), ImpactLevel::Neutral),
                    GraphicsPreset::High => ("PC HIGH · RICHER SHADOWS & DISTANCE".into(), ImpactLevel::Warm),
                    GraphicsPreset::Ultra => ("PC ULTRA · MAX VISUALS & HIGH GPU LOAD".into(), ImpactLevel::Hot),
                    GraphicsPreset::Custom => ("CUSTOM F10 OVERRIDES PRESERVED".into(), ImpactLevel::Neutral),
                }),
                kind: RowKind::Picker {
                    value: cfg.graphics_preset.label().into(),
                    count: GraphicsPreset::SELECTABLE.len(),
                },
            },
            UiRow {
                id: RowId::ControlsMode,
                label: "PC Controls".into(),
                desc_title: "PC KEYBOARD & MOUSE CONTROLS".into(),
                desc_body: "Native PC (TrueKeys) binds the title's keyboard & mouse actions natively with PC key icons while leaving game\\ completely untouched and keeping live controller hot-swap active. Built-in Pad Emulation uses Hurricane's fallback F10 -> Keys mapper.".into(),
                impact: Some(if cfg.truekeys_enabled {
                    ("NATIVE PC KB+M + PC ICONS · PAD HOT-SWAP".into(), ImpactLevel::Cool)
                } else {
                    ("BUILT-IN PAD EMULATION · EDIT IN F10 -> KEYS".into(), ImpactLevel::Neutral)
                }),
                kind: RowKind::Picker {
                    value: if cfg.truekeys_enabled {
                        "Native PC (TrueKeys)".into()
                    } else {
                        "Built-in Pad Emulation".into()
                    },
                    count: 2,
                },
            },
            UiRow {
                id: RowId::PerfOverlay,
                label: "FPS Counter (F9)".into(),
                desc_title: "IN-GAME FPS COUNTER (F9)".into(),
                desc_body: "Shows live FPS and frame-time smoothness in the corner of your screen. Press F9 anytime in-game to cycle or hide it with zero FPS cost.".into(),
                impact: Some(("0% FPS COST · PRESS F9 ANYTIME IN-GAME".into(), ImpactLevel::Cool)),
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
                desc_title: "DISCORD & OBS CAPTURE MODE".into(),
                desc_body: if is_nvidia {
                    "Keeps Discord screen share, Discord Clips, and OBS Studio smooth without tanking FPS. Tip: disable Discord's Legacy Game Overlay when using DLSS Frame Gen.".into()
                } else {
                    "Keeps Discord screen share, Discord Clips, and OBS Studio smooth without tanking FPS. Tip: disable Discord's Legacy Game Overlay when using FSR Frame Gen.".into()
                },
                impact: Some(if cfg.capture_mode {
                    ("CAPTURE MODE ON · SMOOTH DISCORD / OBS / CLIPS".into(), ImpactLevel::Cool)
                } else {
                    ("MAX RAW FPS · TURN ON WHEN STREAMING OR RECORDING".into(), ImpactLevel::Neutral)
                }),
                kind: RowKind::Toggle(cfg.capture_mode),
            },
            UiRow {
                id: RowId::AdvancedInfo,
                label: "Advanced Settings".into(),
                desc_title: "SIMPLE VS ADVANCED MODE".into(),
                desc_body: if adv {
                    "ON — unlocks the ADVANCED tab with CPU compile threads, audio anti-crackle, low-latency, experimental graphics, and build rollback tools.".into()
                } else {
                    "OFF (Recommended) — Hurricane auto-tunes your hardware and controls automatically. Turn ON only if you want extra troubleshooting or power-user settings.".into()
                },
                impact: Some((
                    if adv { "ADVANCED TAB UNLOCKED".into() } else { "SIMPLE CLEAN MODE · AUTO-TUNED".into() },
                    ImpactLevel::Neutral,
                )),
                kind: RowKind::Toggle(cfg.advanced_info),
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
                "30" => ("GPU & CPU: LOW · COOLEST & QUIETEST".into(), ImpactLevel::Cool),
                "40" | "45" => ("GPU & CPU: MEDIUM · COOLER (GREAT FOR LAPTOPS)".into(), ImpactLevel::Cool),
                "60" => ("EXACT 60 FPS CAP (WORKS WITH FRAME GEN)".into(), ImpactLevel::Cool),
                "90" => ("EXACT 90 FPS CAP (WORKS WITH FRAME GEN)".into(), ImpactLevel::Warm),
                "120" | "144" | "165" | "240" => ("HIGH-REFRESH DISPLAY CAP (WORKS WITH FRAME GEN)".into(), ImpactLevel::Warm),
                _ => ("UNCAPPED · MAXIMUM PC FRAME RATE".into(), ImpactLevel::Warm),
            };
            let fps_display = if cfg.frame_rate == "default" {
                "Unlimited".to_owned()
            } else {
                format!("{} FPS", cfg.frame_rate)
            };
            let upscaler_mode_impact = match cfg.upscaler_mode.as_str() {
                "native" => ("100% NATIVE RENDER — MAX SHARPNESS & HIGHEST GPU LOAD".into(), ImpactLevel::Hot),
                "ultra quality" => ("77% SCALE · SHARPEST UPSCALED IMAGE, WARMER".into(), ImpactLevel::Warm),
                "quality" => ("67% SCALE · RECOMMENDED BALANCE OF CLARITY & FPS".into(), ImpactLevel::Cool),
                "balanced" => ("58% SCALE · HIGHER FPS (SOFTER SHADOWS AT 1080P)".into(), ImpactLevel::Cool),
                _ => ("33–50% SCALE · COOLEST TEMPS & MAX FPS".into(), ImpactLevel::Cool),
            };
            let fg_impact = match cfg.frame_generation.as_str() {
                "off" => ("NATIVE FRAMES · LOWEST INPUT LAG".into(), ImpactLevel::Neutral),
                "2x" => ("2X SMOOTHNESS · RECOMMENDED BALANCE".into(), ImpactLevel::Cool),
                _ => ("3X–4X SMOOTHNESS · HIGHER GPU LOAD & INPUT LAG".into(), ImpactLevel::Warm),
            };
            let mut rows = vec![
                UiRow {
                    id: RowId::Resolution,
                    label: "Resolution".into(),
                    desc_title: "SCREEN RESOLUTION".into(),
                    desc_body: if exceeds {
                        format!(
                            "Higher than your {}×{} monitor! Rendering extra pixels raises GPU heat and lowers FPS. Pick {}×{} (Native) instead.",
                            hw.monitor_w, hw.monitor_h, hw.monitor_w, hw.monitor_h
                        )
                    } else {
                        format!(
                            "Matches your monitor ({}×{}) by default for crisp visuals and smooth FPS without hidden 4K overhead.",
                            hw.monitor_w, hw.monitor_h
                        )
                    },
                    impact: Some(res_impact),
                    kind: RowKind::Picker { value: cfg.resolution_display_label(hw), count: res_count },
                },
            ];
            if cfg.ultrawide_virtual_hud_supported(hw)
                || matches!((hw.monitor_w, hw.monitor_h), (3440, 1440) | (5120, 1440))
            {
                let eligible = cfg.console == "series-x" && cfg.ultrawide_virtual_hud_supported(hw);
                rows.push(UiRow {
                    id: RowId::UltrawideVirtualHud,
                    label: "Ultrawide Virtual HUD (Exp.)".into(),
                    desc_title: "EXPERIMENTAL ULTRAWIDE VIRTUAL HUD".into(),
                    desc_body: "Expands the minimap & gameplay HUD onto the full 21:9 / 32:9 edges (sets LARP_EXPERIMENTAL_VIRTUAL_HUD=1 and syncs F10 HUD placement = screen edges) on Xbox Series X. Note: widening the UI stage also causes the title's live 16:9 loading screens to crop slightly vertically. Turn Off to restore the centered 16:9 safe zone.".into(),
                    impact: Some(if cfg.ultrawide_virtual_hud && !eligible {
                        ("REQUIRES XBOX SERIES X & 3440×1440 / 5120×1440".into(), ImpactLevel::Warm)
                    } else if cfg.ultrawide_virtual_hud {
                        ("EXPERIMENTAL · FULL ULTRAWIDE HUD EDGES".into(), ImpactLevel::Warm)
                    } else {
                        ("OFF BY DEFAULT · STOCK 16:9 HUD".into(), ImpactLevel::Neutral)
                    }),
                    kind: RowKind::Toggle(cfg.ultrawide_virtual_hud),
                });
            }
            rows.extend([
                UiRow {
                    id: RowId::DisplayMode,
                    label: "Display Mode".into(),
                    desc_title: "DISPLAY MODE".into(),
                    desc_body: "Borderless fills your screen with instant Alt-Tab and full G-SYNC / FreeSync smoothness. Windowed runs in a movable window.".into(),
                    impact: Some(("MINIMIZING AUTO-SAVES POWER & HEAT".into(), ImpactLevel::Cool)),
                    kind: RowKind::Picker {
                        value: if cfg.display_mode == "windowed" { "Windowed".into() } else { "Borderless".into() },
                        count: 2,
                    },
                },
                UiRow {
                    id: RowId::FrameRate,
                    label: "Frame-Rate Cap".into(),
                    desc_title: "MAXIMUM FPS LIMIT (FG-AWARE)".into(),
                    desc_body: "Caps your total displayed FPS — including Frame Generation. Unlimited is recommended; you can pick 30–240 for steady pacing. Start & pause menus auto-cap to 30 FPS while the World Map stays uncapped.".into(),
                    impact: Some(fps_impact),
                    kind: RowKind::Picker { value: fps_display, count: 10 },
                },
                UiRow {
                    id: RowId::Upscaler,
                    label: "Upscaler".into(),
                    desc_title: if is_nvidia {
                        "IMAGE UPSCALING (NVIDIA DLSS / FSR)".into()
                    } else {
                        "IMAGE UPSCALING (AMD FSR 4 / 3.1)".into()
                    },
                    desc_body: if is_nvidia {
                        "Uses your RTX card's AI cores (DLSS) to boost frame rate and keep your GPU cooler while keeping the image sharp.".into()
                    } else {
                        "Uses AMD FSR to boost frame rate and keep your GPU cooler (automatically uses FSR 4 on RX 9000 cards, FSR 3.1 on older GPUs).".into()
                    },
                    impact: Some(if cfg.upscaler == "off" {
                        ("NATIVE CONSOLE SCALER · HIGHER GPU LOAD".into(), ImpactLevel::Warm)
                    } else {
                        ("BOOSTS FPS & LOWERS GPU HEAT".into(), ImpactLevel::Cool)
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
                    desc_title: "UPSCALING SHARPNESS VS FPS".into(),
                    desc_body: "Quality looks nearly identical to native while boosting FPS and keeping temps down. Native AA gives max sharpness with the highest GPU load.".into(),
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
                    desc_body: if is_nvidia {
                        "Generates smooth extra frames between real ones so 45 FPS feels like 90 FPS. 2X is the sweet spot; turn Off for lowest aiming latency.".into()
                    } else {
                        "Generates an extra smooth frame between real ones (2X AMD FSR Frame Gen). Turn Off if you prefer native frames with lowest latency.".into()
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
                UiRow {
                    id: RowId::DepthOfField,
                    label: "Depth of Field".into(),
                    desc_title: "CAMERA FOCUS & AIMING BLUR".into(),
                    desc_body: "Blurs the character and background while aiming. Turn OFF for crisper aiming and less character shimmer with Frame Generation. Also live in F10.".into(),
                    impact: Some(if cfg.depth_of_field {
                        ("CONSOLE STANDARD · ON BY DEFAULT".into(), ImpactLevel::Neutral)
                    } else {
                        ("CRISPER AIMING · LESS FG WOBBLE".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Toggle(cfg.depth_of_field),
                },
                UiRow {
                    id: RowId::Hdr,
                    label: "HDR10".into(),
                    desc_title: "HIGH DYNAMIC RANGE (HDR10)".into(),
                    desc_body: "Enables richer highlights and deeper shadows on HDR monitors and TVs. Turn on Windows HDR first. Zero performance cost.".into(),
                    impact: Some(("NO PERFORMANCE OR HEAT IMPACT".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Toggle(cfg.hdr),
                },
            ]);
            rows
        }
        Tab::Advanced => {
            let preload_n = cfg.effective_preload_threads(hw);
            let preload_impact = match cfg.preload_threads.as_str() {
                "low" => (format!("COOLEST CPU ({preload_n} THREADS · LAPTOP SAFE)"), ImpactLevel::Cool),
                "high" => (format!("WARMER CPU ({preload_n} THREADS · 80–90°C)"), ImpactLevel::Warm),
                "max" => (format!("VERY HOT CPU ({preload_n} THREADS · 90–100°C)"), ImpactLevel::Hot),
                _ => (format!("SAFE & BALANCED ({preload_n} THREADS · RECOMMENDED)"), ImpactLevel::Cool),
            };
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
            let mut rows = vec![
                UiRow {
                    id: RowId::CaptureMode,
                    label: "Streaming / Recording Mode".into(),
                    desc_title: "DISCORD & OBS CAPTURE MODE".into(),
                    desc_body: if is_nvidia {
                        "Uses composed borderless (LARP_BORDERLESS_COMPOSED=1) and unthrottled normal-priority workers so Discord screen share, Clips, and OBS stay smooth with DLSS Frame Gen. Turn OFF for lowest latency (Independent Flip) when not streaming.".into()
                    } else {
                        "Uses composed borderless (LARP_BORDERLESS_COMPOSED=1) and unthrottled normal-priority workers so Discord screen share, Clips, and OBS stay smooth with FSR Frame Gen. Turn OFF for lowest latency (Independent Flip) when not streaming.".into()
                    },
                    impact: Some(if cfg.capture_mode {
                        ("ON · SMOOTH DISCORD / OBS (+1–2F DWM LAG)".into(), ImpactLevel::Cool)
                    } else {
                        ("OFF · LOWEST LATENCY (INDEPENDENT FLIP)".into(), ImpactLevel::Neutral)
                    }),
                    kind: RowKind::Toggle(cfg.capture_mode),
                },
                UiRow {
                    id: RowId::HardwareProfile,
                    label: "PC Performance Tier".into(),
                    desc_title: "AUTO PC PERFORMANCE TIER".into(),
                    desc_body: "Automatically sizes texture cache, command-list workers, and streaming staging buffers for your GPU VRAM and CPU threads. Leave on Auto.".into(),
                    impact: Some(("AUTO-TUNED FOR YOUR PC HARDWARE".into(), ImpactLevel::Cool)),
                    kind: RowKind::Picker { value: cfg.profile.label(hw), count: ProfileChoice::ALL.len() },
                },
                UiRow {
                    id: RowId::PreloadThreads,
                    label: "Shader Compile CPU Load".into(),
                    desc_title: "STARTUP SHADER COMPILE THREADS".into(),
                    desc_body: format!(
                        "Auto scales to {preload_n} threads based on your CPU, RAM, and GPU (AMD RDNA4 capped at 4, RDNA2/3 at 8, Strix Halo UMA up to 24 with ≥32 GB OS RAM) for fast first-boot shader compilation without OOM."
                    ),
                    impact: Some(preload_impact),
                    kind: RowKind::Picker {
                        value: cfg.preload_threads_label(hw),
                        count: 4,
                    },
                },
            ];
            if is_nvidia {
                rows.push(UiRow {
                    id: RowId::MfgUnlocker,
                    label: "Multi-Frame Gen (3X–6X)".into(),
                    desc_title: "MULTI-FRAME GENERATION UNLOCKER".into(),
                    desc_body: "Exposes 3X–6X Multi-Frame Generation on compatible RTX 40/50 cards (LARP_MFG_UNLOCKER=1). Leave Off if you use standard 2X.".into(),
                    impact: Some(("RTX 40/50 ONLY · HIGHER GPU POWER".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Toggle(cfg.mfg_unlocker),
                });
                rows.push(UiRow {
                    id: RowId::RayReconstruction,
                    label: "DLSS Ray Reconstruction".into(),
                    desc_title: "EXPERIMENTAL DLSS RAY RECONSTRUCTION".into(),
                    desc_body: if cfg.has_dlssd {
                        "Experimental RTX AI denoiser for RT reflections & shadows (bin\\dlss\\nvngx_dlssd.dll ready, LARP_RR=1). Uses slightly more GPU/VRAM.".into()
                    } else {
                        "Experimental RTX AI denoiser (LARP_RR=1). Needs bin\\dlss\\nvngx_dlssd.dll — falls back safely to normal DLSS if missing.".into()
                    },
                    impact: Some(if !cfg.has_dlssd {
                        ("REQUIRES bin\\dlss\\nvngx_dlssd.dll".into(), ImpactLevel::Warm)
                    } else if cfg.ray_reconstruction {
                        ("EXPERIMENTAL · SMOOTHER RT REFLECTIONS".into(), ImpactLevel::Warm)
                    } else {
                        ("OFF BY DEFAULT · DLL READY".into(), ImpactLevel::Neutral)
                    }),
                    kind: RowKind::Toggle(cfg.ray_reconstruction),
                });
            } else if is_amd {
                rows.push(UiRow {
                    id: RowId::AntiLag2,
                    label: "AMD Anti-Lag 2 (Low Latency)".into(),
                    desc_title: "AMD RADEON ANTI-LAG 2 (DX12 SDK)".into(),
                    desc_body: "AMD's official low-latency mode (amdxc64.dll, LARP_ANTILAG2=1) — cuts input lag on RX 5000+ with Adrenalin 24.5.1+. Synced with F10.".into(),
                    impact: Some(if cfg.amd_anti_lag2 {
                        ("LOWER INPUT LAG · FSR FG SAFE".into(), ImpactLevel::Cool)
                    } else {
                        ("OFF · HIGHER INPUT DELAY".into(), ImpactLevel::Neutral)
                    }),
                    kind: RowKind::Toggle(cfg.amd_anti_lag2),
                });
            }
            rows.extend([
                UiRow {
                    id: RowId::AudioBuffer,
                    label: "Audio Buffer (Anti-Crackle)".into(),
                    desc_title: "SPATIAL AUDIO RING BUFFER".into(),
                    desc_body: "Prevents audio crackling on laptops, Bluetooth headphones, or USB DACs. Leave on Auto, or raise to High/Safe if you hear pops.".into(),
                    impact: Some(("ZERO FPS COST · ELIMINATES CRACKLE".into(), ImpactLevel::Cool)),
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
                    desc_body: "Forces clean 2-channel stereo (LARP_AUDIO_FORCE_STEREO=1). Turn On only if you hear buzzing or robotic sound on a USB DAC (Focusrite, etc.).".into(),
                    impact: Some(("NO PERFORMANCE IMPACT".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Toggle(cfg.audio_force_stereo),
                },
                UiRow {
                    id: RowId::SkipIntro,
                    label: "Skip Intro Video".into(),
                    desc_title: "SKIP STARTUP INTRO VIDEO".into(),
                    desc_body: "Passes -skipToIIS to jump straight to loading without playing the startup movie every boot (On by default).".into(),
                    impact: Some(("FASTER BOOT · ON BY DEFAULT".into(), ImpactLevel::Neutral)),
                    kind: RowKind::Toggle(cfg.skip_intro),
                },
                UiRow {
                    id: RowId::ResetConsoleDefaults,
                    label: "Reset Console Graphics".into(),
                    desc_title: "RESTORE STOCK CONSOLE VISUALS".into(),
                    desc_body: if cfg.risky_shadow_overrides.is_empty() {
                        "Resets custom F10 engine tweaks (TAA, shadows, LOD, water, densities) back to stock Xbox Series X/S defaults while keeping saves, resolution, and upscaler.".into()
                    } else {
                        format!(
                            "Warning — risky settings.ini overrides ({}) can cause blocky 16×16 black shadow squares around characters. Click RESET to restore clean stock console defaults while keeping saves and upscaler.",
                            cfg.risky_shadow_overrides.join(", ")
                        )
                    },
                    impact: Some((
                        if !cfg.risky_shadow_overrides.is_empty() {
                            "RISKY SHADOW / TAA OVERRIDE — CLICK RESET".into()
                        } else if cfg.custom_f10_overrides == 0 {
                            "CLEAN CONSOLE STANDARD ACTIVE".into()
                        } else {
                            format!("{} CUSTOM F10 OVERRIDE(S) DETECTED", cfg.custom_f10_overrides)
                        },
                        if cfg.custom_f10_overrides == 0 && cfg.risky_shadow_overrides.is_empty() {
                            ImpactLevel::Cool
                        } else {
                            ImpactLevel::Warm
                        },
                    )),
                    kind: RowKind::ActionButton {
                        value: if !cfg.risky_shadow_overrides.is_empty() {
                            format!("{} Risky Override(s)", cfg.risky_shadow_overrides.len())
                        } else if cfg.custom_f10_overrides == 0 {
                            "Stock Console Default".into()
                        } else {
                            format!("{} Custom Override(s)", cfg.custom_f10_overrides)
                        },
                        button: "RESET".into(),
                        action: Action::ResetConsoleDefaults,
                        ok: cfg.custom_f10_overrides == 0 && cfg.risky_shadow_overrides.is_empty(),
                    },
                },
                UiRow {
                    id: RowId::ImportBuild,
                    label: "Import / Drop Update (.zip / .exe)".into(),
                    desc_title: "DRAG & DROP SELF-UPDATER".into(),
                    desc_body: "Drag & drop any Hurricane .zip, extracted folder, Hurricane.exe, or engine .exe anywhere onto this window (or click IMPORT). Safely updates binaries/DLLs/locales & preserves saves, caches, mods, and .ini files.".into(),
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
                    label: "Roll Back Archived Build".into(),
                    desc_title: "1-CLICK VERSION ROLLBACK".into(),
                    desc_body: "Open the list of previously installed versions in bin\\ and click ACTIVATE BUILD to roll back in one click (saves & shaders stay untouched).".into(),
                    impact: None,
                    kind: RowKind::Picker {
                        value: sel_build_txt,
                        count: cfg.archived_builds.len(),
                    },
                },
                UiRow {
                    id: RowId::DiagnosticsMode,
                    label: "Detailed Performance Log".into(),
                    desc_title: "BENCHMARK & TIMING LOG".into(),
                    desc_body: "Writes extra frame-pacing telemetry (LARP_CARD_TIMES=1, LARP_SUBMIT_STATS=1) to logs\\play.log for bug reports. Keep Off during normal play.".into(),
                    impact: Some(if cfg.diagnostics_mode {
                        ("SLIGHT CPU OVERHEAD (DEBUGGING)".into(), ImpactLevel::Warm)
                    } else {
                        ("OFF FOR MAXIMUM SPEED".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Toggle(cfg.diagnostics_mode),
                },
                UiRow {
                    id: RowId::DredMode,
                    label: "GPU Crash Details (DRED)".into(),
                    desc_title: "D3D12 DEVICE REMOVED DIAGNOSTICS".into(),
                    desc_body: "Enables D3D12 DRED breadcrumbs & page-fault reporting (LARP_D3D12_DRED=1) so GPU hang logs pinpoint the exact failing command/shader. Keep Off unless reproducing a GPU hang.".into(),
                    impact: Some(if cfg.dred_mode {
                        ("EXTRA GPU OVERHEAD (CRASH DEBUG)".into(), ImpactLevel::Warm)
                    } else {
                        ("OFF FOR MAXIMUM SPEED".into(), ImpactLevel::Cool)
                    }),
                    kind: RowKind::Toggle(cfg.dred_mode),
                },
            ]);
            if cfg.pgo_gen_exe().is_file() || cfg.pgo_gen_mode {
                rows.push(UiRow {
                    id: RowId::PgoGenMode,
                    label: "PGO Profile Capture Mode".into(),
                    desc_title: "PGO-GEN PROFILE CAPTURE".into(),
                    desc_body: "Temporarily swaps in bin\\larp.pgo-gen.exe to capture fresh .profraw telemetry, then auto-restores on exit.".into(),
                    impact: Some(("DEVELOPER TOOL · LOWER FPS WHILE CAPTURING".into(), ImpactLevel::Warm)),
                    kind: RowKind::Toggle(cfg.pgo_gen_mode),
                });
            }
            rows
        }
        Tab::Builds => {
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
                    "Checks GitHub for a newer Hurricane update. Downloads and installs automatically while keeping all your saves, mods, and settings untouched.".to_owned(),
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
                    "Update installed cleanly! Your previous version was archived automatically.".to_owned(),
                ),
                crate::updater::UpdateState::Error(msg) => (
                    msg.clone(),
                    "RETRY".to_owned(),
                    Action::CheckUpdates,
                    false,
                    "Could not reach GitHub Releases. Click RETRY to try again, or turn on Advanced Settings to import an offline .zip.".to_owned(),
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
                    id: RowId::SnatchSavesAuto,
                    label: "Auto-Import Existing Saves".into(),
                    desc_title: "AUTOMATIC SAVE IMPORTER".into(),
                    desc_body: "Scans other build folders on this PC for your newest saves and copies them in safely. Never overwrites progress without backing up first.".into(),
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
                    desc_body: "Manually pick any old build or saves folder to copy your progress in safely. Current saves are backed up automatically first.".into(),
                    impact: None,
                    kind: RowKind::ActionButton {
                        value: "Pick build or saves folder".into(),
                        button: "BROWSE".into(),
                        action: Action::ImportSavesFolder,
                        ok: cfg.save_file_count > 0,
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
                    label: "Restore Save Backup".into(),
                    desc_title: "RESTORE SAVE SNAPSHOT (1-CLICK)".into(),
                    desc_body: "Open your timestamped save backups (newest first) and click RESTORE BACKUP. Your current saves are backed up automatically first.".into(),
                    impact: None,
                    kind: RowKind::Picker {
                        value: sel_backup_txt,
                        count: cfg.save_backups.len(),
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
                    label: "Clear Shader Cache".into(),
                    desc_title: "SAFE SHADER CACHE RESET".into(),
                    desc_body: "Clears compiled shaders ONLY (fixes graphical glitches after a GPU driver update). Never touches your saves, mods, or settings.".into(),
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
            let mut list = Vec::new();
            let manifest = crate::mods::load_manifest(&cfg.root_dir);
            if cfg.mods.is_empty() {
                list.push(UiRow {
                    id: RowId::EmptyMods,
                    label: "No .asi mods installed yet".into(),
                    desc_title: "SMART ASI MOD MANAGER".into(),
                    desc_body: "Click INSTALL MOD below, drag & drop any .zip / .asi / .dll mod onto Hurricane, or 1-click install a verified GitHub mod below. Missing ViceHook.dll / ScriptHookVI.dll runtimes are detected automatically from PE imports.".into(),
                    impact: Some(("DRAG & DROP .ZIP / .ASI OR PICK BELOW".into(), ImpactLevel::Cool)),
                    kind: RowKind::Info("Drop .zip/.asi or pick below".into()),
                });
            } else {
                for (idx, m) in cfg.mods.iter().enumerate() {
                    let missing_badge = m
                        .missing_deps
                        .first()
                        .map(|d| format!("NEEDS {}", crate::mods::runtime_label(d).trim_end_matches(".dll").to_ascii_uppercase()));
                    let dep_line = if !m.missing_deps.is_empty() {
                        let names = m
                            .missing_deps
                            .iter()
                            .map(|d| crate::mods::runtime_label(d))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("Missing required runtime: {names}. Click FIX DEPS below to auto-install the verified official runtime.")
                    } else if !m.required_deps.is_empty() {
                        let names = m
                            .required_deps
                            .iter()
                            .map(|d| crate::mods::runtime_label(d))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("Verified PE dependency: {names} present in mods\\.")
                    } else {
                        "Standalone .asi plugin (no external runtime DLL required).".to_owned()
                    };
                    let state_line = if m.enabled {
                        "Enabled — loads automatically on launch. Click row to disable or REMOVE to uninstall cleanly."
                    } else {
                        "Disabled — skipped on launch. Click row to re-enable or REMOVE to uninstall cleanly."
                    };
                    let label = match &m.version {
                        Some(v) => format!("{}  ({v})", m.name),
                        None => m.name.clone(),
                    };
                    list.push(UiRow {
                        id: RowId::ModItem(idx),
                        label,
                        desc_title: format!("INSTALLED · {}", m.name.to_ascii_uppercase()),
                        desc_body: format!("{state_line} {dep_line}"),
                        impact: if !m.missing_deps.is_empty() {
                            Some(("MISSING DEPENDENCY — CLICK FIX DEPS".into(), ImpactLevel::Warm))
                        } else if m.enabled {
                            Some(("INSTALLED & ACTIVE IN MODS\\".into(), ImpactLevel::Cool))
                        } else {
                            Some(("INSTALLED · DISABLED".into(), ImpactLevel::Neutral))
                        },
                        kind: RowKind::ModToggle {
                            enabled: m.enabled,
                            missing_dep: missing_badge,
                            uninstall_idx: idx,
                        },
                    });
                }
            }

            let is_busy = mod_busy.is_some();
            for (cidx, cm) in mod_catalog.iter().enumerate() {
                let installed = crate::mods::is_catalog_mod_installed(&cfg.root_dir, cm, &manifest);
                let req_note = if cm.requires.is_empty() {
                    String::new()
                } else {
                    let names = cm
                        .requires
                        .iter()
                        .map(|r| crate::mods::runtime_label(r))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(" Auto-installs {names} if missing.")
                };
                let value = if installed {
                    format!("Installed · {}", cm.version)
                } else {
                    format!("{} · by {}", cm.version, cm.author)
                };
                let button = if is_busy {
                    "BUSY...".to_owned()
                } else if installed {
                    "REINSTALL".to_owned()
                } else {
                    "INSTALL".to_owned()
                };
                list.push(UiRow {
                    id: RowId::CatalogMod(cidx),
                    label: cm.name.clone(),
                    desc_title: format!("VERIFIED CATALOG · {}", cm.name.to_ascii_uppercase()),
                    desc_body: format!("{} ({} by {}).{req_note} Official GitHub release verified by SHA-256.", cm.summary, cm.version, cm.author),
                    impact: Some((
                        if installed {
                            "SHA-256 VERIFIED · INSTALLED IN MODS\\".into()
                        } else {
                            "1-CLICK SHA-256 VERIFIED GITHUB INSTALL".into()
                        },
                        if installed { ImpactLevel::Cool } else { ImpactLevel::Neutral },
                    )),
                    kind: RowKind::ActionButton {
                        value,
                        button,
                        action: Action::InstallCatalogMod(cidx),
                        ok: installed,
                    },
                });
            }
            list
        }
        Tab::Credits => {
            let short_ver = short_version_tag(BUILD_TAG);
            vec![
            UiRow {
                id: RowId::CreditHurricane,
                label: "Hurricane — Flower in a Hurricane".into(),
                desc_title: "HURRICANE · BY KHAMELI0N".into(),
                desc_body: format!("Maintained by Khameli0n alongside Google Gemini (v1 → {short_ver}) to keep the PC version simple, smooth, and reliable out of the box — backed by real play.log telemetry, profiling, and fresh PGO. Hurricane never accepts donations, subscriptions, or payments: modding stays free."),
                impact: Some(("100% FREE · NO DONATIONS · GPL-3.0-OR-LATER".into(), ImpactLevel::Cool)),
                kind: RowKind::Info("Khameli0n · Community Build".into()),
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
                id: RowId::CreditSupportLink,
                label: "Community Support (Fluxer)".into(),
                desc_title: "HURRICANE COMMUNITY SUPPORT · FLUXER".into(),
                desc_body: "Join the official Hurricane Fluxer channel for live troubleshooting, hardware settings help, mod support, and release announcements.".into(),
                impact: Some(("LIVE COMMUNITY HELP & UPDATES".into(), ImpactLevel::Cool)),
                kind: RowKind::ActionButton {
                    value: "fluxer.gg/q9FQZZRX".into(),
                    button: "JOIN".into(),
                    action: Action::OpenSupport,
                    ok: true,
                },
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
        ]
        }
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
        if hw.commit_ok() {
            format!("System managed · {} GB commit", hw.commit_gb)
        } else {
            format!("System managed · {} GB idle", hw.commit_gb)
        }
    } else {
        format!("Fixed · {} GB commit", hw.commit_gb)
    };

    let (vr_label, vr_title, vr_body, vr_val, vr_act) = match hw.vendor {
        GpuVendor::Nvidia => match heap {
            HeapStatus::Ok(mb) => (
                "NVIDIA Shader Heap (Profile)",
                "NVIDIA DRIVER SHADER HEAP",
                format!("Driver shader heap is raised to {mb} MiB for larp-hurricane.exe, preventing random 0x887A0005 device resets during heavy world streaming."),
                format!("{mb} MiB raised"),
                None,
            ),
            HeapStatus::Low(mb) => (
                "NVIDIA Shader Heap (Profile)",
                "NVIDIA DRIVER SHADER HEAP (ACTION NEEDED)",
                format!("Your NVIDIA shader heap is still at the {mb} MiB driver default. Click Fix Now to automatically raise it for larp-hurricane.exe (one-time Windows Admin prompt) and eliminate 0x887A0005 device-lost crashes."),
                format!("{mb} MiB (too low)"),
                Some(("Fix Now".into(), Action::FixNvidiaHeap)),
            ),
            HeapStatus::Checking => (
                "NVIDIA Shader Heap (Profile)",
                "CHECKING NVIDIA SHADER HEAP...",
                "Probing the active NVIDIA driver profile for larp-hurricane.exe in the background.".into(),
                "Checking…".into(),
                None,
            ),
            _ => (
                "NVIDIA Shader Heap (Profile)",
                "NVIDIA DRIVER SHADER HEAP",
                "Could not verify the NVIDIA shader heap profile automatically. Click Fix Now to apply the recommended shader heap profile.".into(),
                "Not verified yet".into(),
                Some(("Fix Now".into(), Action::FixNvidiaHeap)),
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
        None if hw.vendor == GpuVendor::Nvidia => "Unknown".into(),
        None => "Optional (Windows default)".into(),
    };
    let hags_act = if hags_lvl != CheckLevel::Ok {
        Some(("AUTO-FIX".into(), Action::FixHagsEnable))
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

    let gh_lvl = setup.graphics_health_level(cfg);
    let gh_val = if cfg.risky_shadow_overrides.is_empty() {
        "Clean console defaults".into()
    } else {
        format!("{} risky override(s)", cfg.risky_shadow_overrides.len())
    };

    let ctrl_lvl = setup.controls_level(cfg);
    let ctrl_val = if !cfg.truekeys_enabled {
        "Pad Emulation (Built-in)".into()
    } else if setup.truekeys_bundled_ok {
        "TrueKeys v0.5.2 Ready".into()
    } else if setup.truekeys_external_ok {
        "External TrueKeys Ready".into()
    } else {
        "Missing Files -> Fallback".into()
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
            desc_body: match pf_lvl {
                CheckLevel::Ok if setup.pagefile_system_managed && hw.commit_ok() => format!(
                    "System managed ({} GB total commit with {} GB physical RAM). Windows expands virtual memory automatically when the game loads dense areas.",
                    hw.commit_gb, hw.ram_gb
                ),
                CheckLevel::Ok if setup.pagefile_system_managed => format!(
                    "System managed ({} GB at idle, {} GB free on OS drive). Windows grows your pagefile automatically during gameplay & shader warmup — nothing you need to change.",
                    hw.commit_gb, setup.os_disk_free_gb
                ),
                CheckLevel::Ok => format!(
                    "Fixed pagefile with {} GB total commit headroom — plenty for gameplay and pipeline compilation.",
                    hw.commit_gb
                ),
                CheckLevel::Warn => format!(
                    "Windows is System Managed ({} GB at idle), but your OS drive only has {} GB free. Free up 20+ GB on C: (or click SETTINGS -> Advanced -> Virtual Memory to add a pagefile on another SSD) so Windows can expand virtual memory safely.",
                    hw.commit_gb, setup.os_disk_free_gb
                ),
                CheckLevel::Fix | CheckLevel::Checking => format!(
                    "Your Windows Pagefile is fixed/disabled and capped at {} GB total commit (recommended 48+ GB). Click AUTO-FIX to switch Virtual Memory to System Managed in 1 click (then reboot once), or click SETTINGS -> Advanced -> Virtual Memory -> Change and check 'Automatically manage'.",
                    hw.commit_gb
                ),
            },
            impact: impact_for(
                pf_lvl,
                "VIRTUAL MEMORY READY",
                "FREE 20+ GB ON OS DRIVE (C:)",
                "CLICK AUTO-FIX (SYSTEM MANAGED)",
            ),
            kind: RowKind::HealthCheck {
                status: pf_lvl,
                badge: pf_lvl.badge().into(),
                value: pf_val,
                action: match pf_lvl {
                    CheckLevel::Fix => Some(("AUTO-FIX".into(), Action::FixPagefileAuto)),
                    CheckLevel::Warn => Some(("SETTINGS".into(), Action::OpenPagefileSettings)),
                    CheckLevel::Ok | CheckLevel::Checking => None,
                },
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
                "Off — Windows Hardware-Accelerated GPU Scheduling is required for DLSS Frame Generation. Click AUTO-FIX to enable it in 1 click (then reboot your PC once), or open Windows Settings -> Display -> Graphics -> Default graphics settings.".into()
            } else {
                "Off — AMD FSR Frame Generation works either way, though enabling HAGS in Windows Graphics Settings can improve frame pacing on Windows 11.".into()
            },
            impact: impact_for(hags_lvl, "READY FOR FRAME GENERATION", "CLICK AUTO-FIX FOR DLSS FG", "CLICK AUTO-FIX"),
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
                "A non-empty bin\\shader-replace\\shader-replace.defines file was found (usually left over from a foreign shader pack) and can break Hurricane's shader replacements. Click CLEAN to remove it right now.".into()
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
                action: setup.shader_defines_nonempty.then(|| ("CLEAN".into(), Action::CleanShaderDefines)),
            },
        },
        UiRow {
            id: RowId::SetupRemappers,
            label: "Controller Remappers".into(),
            desc_title: "CONTROLLER REMAPPER CONFLICT CHECK".into(),
            desc_body: if setup.remappers.is_empty() {
                if setup.steam_running {
                    "No third-party controller remappers running (DS4Windows, reWASD, etc.). Steam is running — if buttons ever feel double-mapped, disable Steam Input in Steam -> Settings -> Controller.".into()
                } else {
                    "None running. Native SDL3 controller support handles Xbox, PlayStation, and Nintendo controllers directly without extra remappers.".into()
                }
            } else {
                format!("Detected running remapper(s): {}. Close them from the Windows system tray (bottom-right next to the clock) — Hurricane already maps Xbox, PlayStation, and Nintendo controllers natively via SDL3.", setup.remappers.join(", "))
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
        UiRow {
            id: RowId::SetupGraphicsHealth,
            label: "Shadow & TAA Settings".into(),
            desc_title: "SETTINGS.INI SHADOW & TAA HEALTH".into(),
            desc_body: if cfg.risky_shadow_overrides.is_empty() {
                "Stock console TAA and shadow defaults are active in data\\7952987A\\settings.ini — clean shadow edges with no known 16×16 black-tile shadow overrides.".into()
            } else {
                format!(
                    "Detected risky settings.ini override(s): {}. Forcing taa=0 under FSR/DLSS or raising screen-space / RT shadows above stock defaults can cause coarse 16×16 black shadow blocks around characters. Click RESET to restore clean console defaults.",
                    cfg.risky_shadow_overrides.join(", ")
                )
            },
            impact: impact_for(gh_lvl, "STOCK SHADOW & TAA DEFAULTS", "RISKY OVERRIDE — CLICK RESET", "CLICK RESET"),
            kind: RowKind::HealthCheck {
                status: gh_lvl,
                badge: gh_lvl.badge().into(),
                value: gh_val,
                action: (gh_lvl != CheckLevel::Ok).then(|| ("RESET".into(), Action::ResetConsoleDefaults)),
            },
        },
        UiRow {
            id: RowId::SetupControls,
            label: "PC Controls (TrueKeys)".into(),
            desc_title: "NATIVE PC CONTROLS & ICON ASSETS".into(),
            desc_body: if !cfg.truekeys_enabled {
                "Built-in Pad Emulation mode is selected. Native TrueKeys DLL injection is paused; keyboard & mouse use Hurricane's F10 -> Keys bindings.".into()
            } else if setup.truekeys_bundled_ok {
                "Staged bin\\truekeys\\truekeys.dll, input_icons_truekeys.gfx, and truekeys.ini are verified cleanly on disk (zero-touch: game\\ untouched, controller hot-swap active).".into()
            } else if setup.truekeys_external_ok {
                "External TrueKeys installation detected in the game folder and active at launch.".into()
            } else {
                "Native TrueKeys mode is selected, but bin\\truekeys\\ files are missing (often after updating from a pre-v90 launcher). Click RESTORE to fetch bin\\truekeys\\ automatically from GitHub.".into()
            },
            impact: impact_for(ctrl_lvl, "PC CONTROLS READY", "MISSING TRUEKEYS — CLICK RESTORE", "RESTORE TRUEKEYS"),
            kind: RowKind::HealthCheck {
                status: ctrl_lvl,
                badge: ctrl_lvl.badge().into(),
                value: ctrl_val,
                action: (ctrl_lvl != CheckLevel::Ok).then(|| ("RESTORE".into(), Action::RestoreTrueKeys)),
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
            let cur = GraphicsPreset::SELECTABLE
                .iter()
                .position(|&p| p == cfg.graphics_preset)
                .unwrap_or(2);
            let options = GraphicsPreset::SELECTABLE
                .iter()
                .enumerate()
                .map(|(i, &p)| {
                    let (sub, badge) = match p {
                        GraphicsPreset::Potato => (
                            "Series S pool · Low shadows/effects · 0.5× distance · 1-level-down textures · 50% traffic",
                            None,
                        ),
                        GraphicsPreset::Low => (
                            "Authentic Xbox Series S console standard · lighter VRAM & shader load (8 GB GPUs)",
                            Some("SERIES S".to_owned()),
                        ),
                        GraphicsPreset::Medium => (
                            "Authentic Xbox Series X console standard · full 6236 MB stream pool (default)",
                            Some("SERIES X".to_owned()),
                        ),
                        GraphicsPreset::High => (
                            "Series X + High world/shadows · 1024×512 water · 1.5× draw & grass · 125% traffic",
                            None,
                        ),
                        GraphicsPreset::Ultra => (
                            "Series X + Ultra world/shadows · 2048×1024 water · 2× draw & grass · 150% traffic",
                            None,
                        ),
                        GraphicsPreset::Custom => unreachable!(),
                    };
                    opt(
                        p.label().into(),
                        Some(sub.into()),
                        badge,
                        p == GraphicsPreset::Medium,
                        i == cur,
                    )
                })
                .collect();
            Some(PickerMeta {
                title: "GRAPHICS QUALITY PRESET".into(),
                subtitle: "Choose a 5-tier PC quality preset (safe RT & TAA defaults kept; F10 edits show as Custom)".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::ControlsMode => {
            let cur = usize::from(!cfg.truekeys_enabled);
            Some(PickerMeta {
                title: "PC CONTROLS MODE".into(),
                subtitle: "Choose native PC keyboard/mouse bindings or built-in pad emulation".into(),
                confirm_label: None,
                options: vec![
                    opt(
                        "Native PC (TrueKeys)".into(),
                        Some("Direct native KB+M action bindings + PC button icons (zero-touch, controller hot-swap intact)".into()),
                        Some("NATIVE".into()),
                        true,
                        cur == 0,
                    ),
                    opt(
                        "Built-in Pad Emulation".into(),
                        Some("Hurricane fallback gamepad-to-KB+M mapper (customizable in F10 -> Keys)".into()),
                        None,
                        false,
                        cur == 1,
                    ),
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
                ("default", "Unlimited", "Uncapped PC frame rate · lowest latency", true),
                ("240", "240 FPS", "Exact 240 FPS cap (120 base w/ 2x · 60 w/ 4x)", false),
                ("165", "165 FPS", "Exact 165 FPS cap for 165 Hz displays", false),
                ("144", "144 FPS", "Exact 144 FPS cap (72 base w/ 2x FG)", false),
                ("120", "120 FPS", "Exact 120 FPS cap (60 base w/ 2x FG)", false),
                ("90", "90 FPS", "Exact 90 FPS cap (45 base w/ 2x FG)", false),
                ("60", "60 FPS", "Exact 60 FPS cap (30 base w/ 2x FG)", false),
                ("45", "45 FPS", "Steady 45 FPS cap · balanced quality & smoothness", false),
                ("40", "40 FPS", "Smooth 40 FPS cap · cooler temps & quieter fans", false),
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
                subtitle: "Limits total displayed FPS (automatically accounts for Frame Generation)".into(),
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
        RowId::PreloadThreads => {
            let is_amd = hw.vendor == crate::hw::GpuVendor::Amd;
            let n_low = crate::config::LauncherConfig::preload_threads_for("low", hw);
            let n_med = crate::config::LauncherConfig::preload_threads_for("medium", hw);
            let n_high = crate::config::LauncherConfig::preload_threads_for("high", hw);
            let n_max = crate::config::LauncherConfig::preload_threads_for("max", hw);
            let vals: [(&str, String, String, Option<&str>, bool); 4] = [
                (
                    "medium",
                    format!("Auto · Fast & Safe ({n_med} threads)"),
                    "Auto-tuned to your CPU, RAM & GPU — fastest safe shader compile".into(),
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
                    "High parallel compile — raises CPU temps (80–90°C)".into(),
                    Some("WARMER"),
                    false,
                ),
                (
                    "max",
                    format!("Maximum · Very Hot ({n_max} threads)"),
                    if is_amd {
                        "Auto-capped on AMD for amdxc64 compiler stability".into()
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
            if let Some(&p) = GraphicsPreset::SELECTABLE.get(idx) {
                cfg.apply_graphics_preset(p)?;
                return Ok((true, Some(format!("Applied {} preset", p.label()))));
            }
        }
        RowId::ControlsMode => {
            cfg.truekeys_enabled = idx == 0;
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
            if let Some(&v) = ["default", "240", "165", "144", "120", "90", "60", "45", "40", "30"].get(idx) {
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
        RowId::PreloadThreads => {
            if let Some(&v) = ["medium", "low", "high", "max"].get(idx) {
                cfg.preload_threads = v.to_owned();
            }
        }
        RowId::ReflexSleep => {
            cfg.reflex_sleep_off = idx == 0;
        }
        RowId::AudioBuffer => {
            if let Some(&v) = ["default", "low", "normal", "high", "safe"].get(idx) {
                cfg.audio_buffer = v.to_owned();
            }
        }
        _ => return Ok((true, None)),
    }
    cfg.save_all()?;
    cfg.scan_console_overrides();
    Ok((true, Some("Settings saved".to_owned())))
}

pub fn apply_row_action(tab: Tab, row: usize, delta: i32, cfg: &mut LauncherConfig, hw: &HardwareInfo) -> Result<Option<String>, String> {
    let rows = rows_for_tab(tab, cfg, hw);
    let Some(item) = rows.get(row) else {
        return Ok(None);
    };
    apply_row_id_action(item.id, delta, cfg, hw)
}

pub fn apply_row_id_action(row_id: RowId, delta: i32, cfg: &mut LauncherConfig, hw: &HardwareInfo) -> Result<Option<String>, String> {
    let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;
    let dir = if delta < 0 { -1isize } else { 1isize };
    match row_id {
        RowId::GameDir
        | RowId::SnatchSavesAuto
        | RowId::ImportSavesFolder
        | RowId::GitHubUpdate
        | RowId::ImportBuild
        | RowId::BackupSaves
        | RowId::ExportSaves
        | RowId::ClearCache
        | RowId::EmptyMods
        | RowId::CatalogMod(_)
        | RowId::CreditHurricane
        | RowId::CreditFoundations
        | RowId::CreditCoreGpu
        | RowId::CreditAmdLinux
        | RowId::CreditInputUi
        | RowId::CreditTesters
        | RowId::CreditSupportLink
        | RowId::CreditRepoLink
        | RowId::CreditUpstreamLink
        | RowId::SetupDriver
        | RowId::SetupPagefile
        | RowId::SetupVendorRuntime
        | RowId::SetupHags
        | RowId::SetupGameFiles
        | RowId::SetupShaders
        | RowId::SetupRemappers
        | RowId::SetupMemoryDisk
        | RowId::SetupGraphicsHealth
        | RowId::SetupControls
        | RowId::ResetConsoleDefaults => return Ok(None),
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
            let cur = GraphicsPreset::SELECTABLE
                .iter()
                .position(|&p| p == cfg.graphics_preset)
                .unwrap_or(2);
            let next_idx = (cur as isize + dir).rem_euclid(GraphicsPreset::SELECTABLE.len() as isize) as usize;
            let next = GraphicsPreset::SELECTABLE[next_idx];
            cfg.apply_graphics_preset(next)?;
            return Ok(Some(format!("Applied {} preset", next.label())));
        }
        RowId::ControlsMode => cfg.truekeys_enabled = !cfg.truekeys_enabled,
        RowId::HardwareProfile => {
            let idx = ProfileChoice::ALL.iter().position(|&p| p == cfg.profile).unwrap_or(0);
            let next = (idx as isize + dir).rem_euclid(ProfileChoice::ALL.len() as isize) as usize;
            cfg.profile = ProfileChoice::ALL[next];
        }
        RowId::SkipIntro => cfg.skip_intro = !cfg.skip_intro,
        RowId::AdvancedInfo => cfg.advanced_info = !cfg.advanced_info,
        RowId::CaptureMode => cfg.capture_mode = !cfg.capture_mode,
        RowId::PerfOverlay => {
            cfg.perf_overlay = cycle_str(&cfg.perf_overlay, &["0", "mini", "1"], dir);
        }
        RowId::Resolution => {
            let choices = crate::config::resolution_choices(hw);
            let refs: Vec<&str> = choices.iter().map(String::as_str).collect();
            cfg.resolution = cycle_str(&cfg.resolution, &refs, dir);
        }
        RowId::UltrawideVirtualHud => cfg.ultrawide_virtual_hud = !cfg.ultrawide_virtual_hud,
        RowId::DisplayMode => {
            cfg.display_mode = cycle_str(&cfg.display_mode, &["borderless", "windowed"], dir);
        }
        RowId::FrameRate => {
            cfg.frame_rate = cycle_str(&cfg.frame_rate, &["default", "240", "165", "144", "120", "90", "60", "45", "40", "30"], dir);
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
        RowId::MfgUnlocker => cfg.mfg_unlocker = !cfg.mfg_unlocker,
        RowId::RayReconstruction => cfg.ray_reconstruction = !cfg.ray_reconstruction,
        RowId::DepthOfField => cfg.depth_of_field = !cfg.depth_of_field,
        RowId::Hdr => cfg.hdr = !cfg.hdr,
        RowId::PreloadThreads => {
            cfg.preload_threads = cycle_str(&cfg.preload_threads, &["medium", "low", "high", "max"], dir);
        }
        RowId::ReflexSleep => cfg.reflex_sleep_off = !cfg.reflex_sleep_off,
        RowId::AntiLag2 => cfg.amd_anti_lag2 = !cfg.amd_anti_lag2,
        RowId::AudioBuffer => {
            cfg.audio_buffer = cycle_str(&cfg.audio_buffer, &["default", "low", "normal", "high", "safe"], dir);
        }
        RowId::AudioForceStereo => cfg.audio_force_stereo = !cfg.audio_force_stereo,
        RowId::DiagnosticsMode => cfg.diagnostics_mode = !cfg.diagnostics_mode,
        RowId::DredMode => cfg.dred_mode = !cfg.dred_mode,
        RowId::PgoGenMode => cfg.pgo_gen_mode = !cfg.pgo_gen_mode,
        RowId::ModItem(idx) => {
            let msg = cfg.toggle_mod(idx)?;
            return Ok(Some(msg));
        }
    }
    cfg.save_all()?;
    cfg.scan_console_overrides();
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
    pub list_max_scroll: usize,
    pub list_visible_rows: usize,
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
                list_max_scroll: 0,
                list_visible_rows: 10,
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

    #[allow(dead_code)]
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

    #[allow(clippy::too_many_arguments)]
    fn rounded_rect_grad_y(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, top: Rgb, bot: Rgb, a: f32) {
        if a <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let (w, h) = (self.w, self.h);
        let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);
        let span = (y1 - y0).max(1.0);
        let ix0 = (x0.floor() as i32 - 1).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = (x1.ceil() as i32 + 1).min(w);
        let iy1 = (y1.ceil() as i32 + 1).min(h);
        let flat_x0 = ((x0 + r + 1.0).ceil() as i32).clamp(ix0, ix1);
        let flat_x1 = ((x1 - r - 1.0).floor() as i32).clamp(ix0, ix1);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let ty = ((py - y0) / span).clamp(0.0, 1.0);
            let rgb = lerp_rgb(top, bot, ty);
            let qy = (py - cy).abs() - hy;
            let row = (y * w) as usize;
            let in_y_flat = py >= y0 + 1.0 && py <= y1 - 1.0 && flat_x0 < flat_x1;
            if in_y_flat {
                for x in ix0..flat_x0 {
                    let pxc = x as f32 + 0.5;
                    let qx = (pxc - cx).abs() - hx;
                    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.001 {
                        blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                    }
                }
                for x in flat_x0..flat_x1 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a);
                }
                for x in flat_x1..ix1 {
                    let pxc = x as f32 + 0.5;
                    let qx = (pxc - cx).abs() - hx;
                    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.001 {
                        blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                    }
                }
            } else {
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
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_grad_x_clipped(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        clip: (f32, f32, f32, f32, f32),
        left: Rgb,
        right: Rgb,
        a0: f32,
        a1: f32,
    ) {
        let (cx0, cy0, cx1, cy1, cr) = clip;
        if x1 <= x0 || y1 <= y0 || cx1 <= cx0 || cy1 <= cy0 {
            return;
        }
        let (w, h) = (self.w, self.h);
        let span = (x1 - x0).max(1.0);
        let ix0 = (x0.max(cx0).floor() as i32 - 1).max(0);
        let iy0 = (y0.max(cy0).floor() as i32 - 1).max(0);
        let ix1 = (x1.min(cx1).ceil() as i32 + 1).min(w);
        let iy1 = (y1.min(cy1).ceil() as i32 + 1).min(h);
        let px = self.px();
        for x in ix0..ix1 {
            let fx0 = x as f32;
            let cov_x = (x1.min(fx0 + 1.0) - x0.max(fx0)).clamp(0.0, 1.0);
            if cov_x <= 0.0 {
                continue;
            }
            let pxc = fx0 + 0.5;
            let t = ((pxc - x0) / span).clamp(0.0, 1.0);
            let rgb = lerp_rgb(left, right, t);
            let a = (a0 + (a1 - a0) * t) * cov_x;
            if a <= 0.001 {
                continue;
            }
            for y in iy0..iy1 {
                let fy0 = y as f32;
                let cov_y = (y1.min(fy0 + 1.0) - y0.max(fy0)).clamp(0.0, 1.0);
                if cov_y <= 0.0 {
                    continue;
                }
                let mask = (0.5 - rounded_rect_sdf(pxc, fy0 + 0.5, cx0, cy0, cx1, cy1, cr)).clamp(0.0, 1.0);
                let eff = a * cov_y * mask;
                if eff > 0.001 {
                    blend_px(&mut px[(y as usize * w as usize + x as usize) * 4..], rgb, eff);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_grad_y_clipped(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        clip: (f32, f32, f32, f32, f32),
        top: Rgb,
        bot: Rgb,
        a: f32,
    ) {
        let (cx0, cy0, cx1, cy1, cr) = clip;
        if a <= 0.0 || x1 <= x0 || y1 <= y0 || cx1 <= cx0 || cy1 <= cy0 {
            return;
        }
        let (w, h) = (self.w, self.h);
        let span = (y1 - y0).max(1.0);
        let ix0 = (x0.max(cx0).floor() as i32 - 1).max(0);
        let iy0 = (y0.max(cy0).floor() as i32 - 1).max(0);
        let ix1 = (x1.min(cx1).ceil() as i32 + 1).min(w);
        let iy1 = (y1.min(cy1).ceil() as i32 + 1).min(h);
        let flat_x0 = (x0.max(cx0 + cr + 1.0).ceil() as i32).clamp(ix0, ix1);
        let flat_x1 = (x1.min(cx1 - cr - 1.0).floor() as i32).clamp(ix0, ix1);
        let px = self.px();
        for y in iy0..iy1 {
            let fy0 = y as f32;
            let cov_y = (y1.min(fy0 + 1.0) - y0.max(fy0)).clamp(0.0, 1.0);
            if cov_y <= 0.0 {
                continue;
            }
            let py = fy0 + 0.5;
            let t = ((py - y0) / span).clamp(0.0, 1.0);
            let rgb = lerp_rgb(top, bot, t);
            let row_a = a * cov_y;
            let row = (y * w) as usize;
            let in_y_flat = py >= cy0 + 1.0 && py <= cy1 - 1.0 && flat_x0 < flat_x1;
            if in_y_flat {
                for x in ix0..flat_x0 {
                    let fx0 = x as f32;
                    let cov_x = (x1.min(fx0 + 1.0) - x0.max(fx0)).clamp(0.0, 1.0);
                    let mask = (0.5 - rounded_rect_sdf(fx0 + 0.5, py, cx0, cy0, cx1, cy1, cr)).clamp(0.0, 1.0);
                    let eff = row_a * cov_x * mask;
                    if eff > 0.001 {
                        blend_px(&mut px[(row + x as usize) * 4..], rgb, eff);
                    }
                }
                for x in flat_x0..flat_x1 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, row_a);
                }
                for x in flat_x1..ix1 {
                    let fx0 = x as f32;
                    let cov_x = (x1.min(fx0 + 1.0) - x0.max(fx0)).clamp(0.0, 1.0);
                    let mask = (0.5 - rounded_rect_sdf(fx0 + 0.5, py, cx0, cy0, cx1, cy1, cr)).clamp(0.0, 1.0);
                    let eff = row_a * cov_x * mask;
                    if eff > 0.001 {
                        blend_px(&mut px[(row + x as usize) * 4..], rgb, eff);
                    }
                }
            } else {
                for x in ix0..ix1 {
                    let fx0 = x as f32;
                    let cov_x = (x1.min(fx0 + 1.0) - x0.max(fx0)).clamp(0.0, 1.0);
                    if cov_x <= 0.0 {
                        continue;
                    }
                    let mask = (0.5 - rounded_rect_sdf(fx0 + 0.5, py, cx0, cy0, cx1, cy1, cr)).clamp(0.0, 1.0);
                    let eff = row_a * cov_x * mask;
                    if eff > 0.001 {
                        blend_px(&mut px[(row + x as usize) * 4..], rgb, eff);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_top_accent_clipped(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, bar_h: f32, left: Rgb, right: Rgb, a: f32) {
        self.fill_grad_x_clipped(x0, y0, x1, (y0 + bar_h).min(y1), (x0, y0, x1, y1, r), left, right, a, a);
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
        let skip_x0 = ((x0 + r + t + 1.5).ceil() as i32).clamp(ix0, ix1);
        let skip_x1 = ((x1 - r - t - 1.5).floor() as i32).clamp(ix0, ix1);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            let row = (y * w) as usize;
            let in_y_interior = py >= y0 + t + 1.5 && py <= y1 - t - 1.5 && skip_x0 < skip_x1;
            if in_y_interior {
                for x in (ix0..skip_x0).chain(skip_x1..ix1) {
                    let pxc = x as f32 + 0.5;
                    let qx = (pxc - cx).abs() - hx;
                    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    let cov = (0.5 - d).clamp(0.0, 1.0).min((d + t + 0.5).clamp(0.0, 1.0));
                    if cov > 0.001 {
                        blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                    }
                }
            } else {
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

    fn draw_swirl_icon(&mut self, cx: f32, cy: f32, r: f32) {
        self.circle(cx, cy, r * 1.05, PILL_BG, 0.92);
        for petal in 0..5 {
            let base_a = petal as f32 * std::f32::consts::TAU / 5.0 - 0.35;
            for step in 0..7 {
                let t = step as f32 / 6.0;
                let ang = base_a + t * 1.12;
                let rad = r * (0.22 + 0.72 * t);
                let px = cx + ang.cos() * rad;
                let py = cy + ang.sin() * rad;
                let dot_r = r * (0.25 - 0.14 * t).max(0.09);
                let col = lerp_rgb(PEACH, PINK, t);
                self.circle(px, py, dot_r, col, 0.96);
            }
        }
        self.circle(cx, cy, r * 0.21, WHITE, 0.98);
    }

    /// Blits a WIC-decoded BGRA thumbnail image cleanly clipped inside the top corners
    /// of a Mod Browser card (`x0..x1, y0..y1`, top corner radius `r`).
    fn draw_bgra_thumb(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, img: &crate::thumbs::ThumbImage) {
        if img.w == 0 || img.h == 0 || img.bgra.len() < (img.w * img.h * 4) as usize {
            return;
        }
        let dst_w = (x1 - x0).max(1.0);
        let dst_h = (y1 - y0).max(1.0);
        let (w, h) = (self.w, self.h);
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(w);
        let iy1 = (y1.ceil() as i32).min(h);
        let px = self.px();
        let sw = img.w as f32;
        let sh = img.h as f32;
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let sy = (((py - y0) / dst_h) * sh).clamp(0.0, sh - 1.0) as u32;
            let drow = (y * w) as usize;
            let srow = (sy * img.w) as usize;
            for x in ix0..ix1 {
                let pxc = x as f32 + 0.5;
                // Clip only the top-left and top-right rounded corners of the card.
                let mask = if py < y0 + r {
                    (0.5 - rounded_rect_sdf(pxc, py, x0, y0, x1, y1 + r, r)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if mask <= 0.001 {
                    continue;
                }
                let sx = (((pxc - x0) / dst_w) * sw).clamp(0.0, sw - 1.0) as u32;
                let si = (srow + sx as usize) * 4;
                let rgb = (img.bgra[si + 2], img.bgra[si + 1], img.bgra[si]);
                let di = (drow + x as usize) * 4;
                if mask >= 0.999 {
                    px[di] = rgb.2;
                    px[di + 1] = rgb.1;
                    px[di + 2] = rgb.0;
                    px[di + 3] = 255;
                } else {
                    blend_px(&mut px[di..], rgb, mask);
                }
            }
        }
    }

    /// Clean procedural Vice-skyline 16:9 preview card when a mod has no external
    /// screenshot or while its live WIC thumbnail is still downloading.
    fn draw_placeholder_thumb(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, seed: u64, accent: Rgb, tag: &str) {
        let top = match seed % 4 {
            0 => (0x35, 0x14, 0x3D),
            1 => (0x1F, 0x18, 0x3F),
            2 => (0x13, 0x28, 0x30),
            _ => (0x3D, 0x15, 0x2C),
        };
        let bot = (0x11, 0x09, 0x1C);
        self.fill_grad_y_clipped(x0, y0, x1, y1, (x0, y0, x1, y1 + r, r), top, bot, 1.0);
        let w = (x1 - x0).max(1.0);
        let h = (y1 - y0).max(1.0);
        let horizon = y0 + h * 0.70;
        // Crisp stylized Vice skyline silhouette along the horizon
        let towers: &[(f32, f32, f32)] = &[
            (0.06, 0.14, 0.16),
            (0.18, 0.28, 0.28),
            (0.32, 0.40, 0.14),
            (0.49, 0.60, 0.22),
            (0.65, 0.74, 0.30),
            (0.79, 0.89, 0.18),
        ];
        for &(tx0, tx1, th) in towers {
            let bx0 = x0 + w * tx0;
            let bx1 = x0 + w * tx1;
            let by0 = (horizon - h * th).max(y0 + 4.0);
            self.fill(bx0, by0, bx1, horizon, (0x11, 0x0A, 0x1A), 0.90);
        }
        self.fill(x0, horizon, x1, y1, (0x0A, 0x06, 0x10), 0.80);
        self.fill(x0, horizon, x1, horizon + 1.4, accent, 0.72);
        if !tag.is_empty() {
            let f = (HEAD_FACE, (h * 0.13).clamp(9.0, 12.0) as u32, 700);
            let fit = self.fitted(tag, f, (w - 20.0).max(32.0));
            let tw = self.width(&fit, f) + 14.0;
            let th = (h * 0.22).clamp(16.0, 22.0);
            let cx = (x0 + x1) * 0.5;
            let cy = y0 + (horizon - y0) * 0.52;
            self.rounded_rect(cx - tw * 0.5, cy - th * 0.5, cx + tw * 0.5, cy + th * 0.5, 3.0, (0x12, 0x0A, 0x1E), 0.88);
            self.rounded_outline(cx - tw * 0.5, cy - th * 0.5, cx + tw * 0.5, cy + th * 0.5, 3.0, 1.0, accent, 0.75);
            self.text_center(cx, cy, &fit, f, WHITE);
        }
    }

    /// Crisp 14px vector icon drawn for each left-sidebar navigation tab.
    fn draw_nav_icon(&mut self, tab: Tab, cx: f32, cy: f32, sz: f32, col: Rgb) {
        let t = (sz * 0.11).max(1.0);
        let r = sz * 0.44;
        match tab {
            Tab::Play => {
                // Crisp play triangle
                let a = (cx - r * 0.55, cy - r * 0.80);
                let b = (cx - r * 0.55, cy + r * 0.80);
                let c = (cx + r * 0.85, cy);
                self.aa_seg(a, b, t, col, 0.96);
                self.aa_seg(b, c, t, col, 0.96);
                self.aa_seg(c, a, t, col, 0.96);
            }
            Tab::Graphics => {
                // Monitor frame + stand
                self.rounded_outline(cx - r, cy - r * 0.78, cx + r, cy + r * 0.42, sz * 0.10, t * 1.4, col, 0.92);
                self.aa_seg((cx - r * 0.45, cy + r * 0.78), (cx + r * 0.45, cy + r * 0.78), t, col, 0.92);
                self.aa_seg((cx, cy + r * 0.42), (cx, cy + r * 0.78), t, col, 0.92);
            }
            Tab::Mods => {
                // 2x2 mod blocks with '+' bottom-right
                let g = r * 0.18;
                self.rounded_outline(cx - r, cy - r, cx - g, cy - g, sz * 0.08, t * 1.2, col, 0.92);
                self.rounded_outline(cx + g, cy - r, cx + r, cy - g, sz * 0.08, t * 1.2, col, 0.92);
                self.rounded_outline(cx - r, cy + g, cx - g, cy + r, sz * 0.08, t * 1.2, col, 0.92);
                let px = cx + (g + r) * 0.5;
                let py = cy + (g + r) * 0.5;
                let pr = (r - g) * 0.45;
                self.aa_seg((px - pr, py), (px + pr, py), t, col, 0.96);
                self.aa_seg((px, py - pr), (px, py + pr), t, col, 0.96);
            }
            Tab::Builds => {
                // Sync / update arrow
                self.rounded_outline(cx - r * 0.82, cy - r * 0.82, cx + r * 0.82, cy + r * 0.82, r * 0.82, t * 1.3, col, 0.88);
                self.aa_seg((cx + r * 0.45, cy - r * 0.92), (cx + r * 0.88, cy - r * 0.45), t, col, 0.96);
            }
            Tab::Setup => {
                // Checkmark
                self.aa_seg((cx - r * 0.72, cy + r * 0.05), (cx - r * 0.15, cy + r * 0.62), t * 1.2, col, 0.96);
                self.aa_seg((cx - r * 0.15, cy + r * 0.62), (cx + r * 0.82, cy - r * 0.55), t * 1.2, col, 0.96);
            }
            Tab::Advanced | Tab::Credits => {
                // Three slider rails
                for dy in [-r * 0.62, 0.0, r * 0.62] {
                    self.aa_seg((cx - r * 0.85, cy + dy), (cx + r * 0.85, cy + dy), t * 0.9, col, 0.88);
                }
                self.circle(cx - r * 0.25, cy - r * 0.62, t * 1.9, col, 0.96);
                self.circle(cx + r * 0.30, cy, t * 1.9, col, 0.96);
                self.circle(cx - r * 0.10, cy + r * 0.62, t * 1.9, col, 0.96);
            }
        }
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
        // Unified HURRICANE | VICE deep-plum vertical gradient (#130C1E -> #0C0713)
        // with a soft Vice-rose top-right ambient radial glow (matching approved design).
        let (w, h) = (self.w as usize, self.h as usize);
        let fw = (w as f32 - 1.0).max(1.0);
        let fh = (h as f32 - 1.0).max(1.0);
        let px = self.px();
        let top_col: Rgb = (0x13, 0x0C, 0x1E);
        let bot_col: Rgb = (0x0C, 0x07, 0x13);
        let glow_cx = fw * 0.92;
        let glow_cy = 0.0f32;
        let glow_rx = (fw * 0.52).max(1.0);
        let glow_ry = (fh * 0.56).max(1.0);
        for y in 0..h {
            let ty = y as f32 / fh;
            let base = lerp_rgb(top_col, bot_col, ty);
            let dy = (y as f32 - glow_cy) / glow_ry;
            let dy2 = dy * dy;
            let row = y * w;
            for x in 0..w {
                let dx = (x as f32 - glow_cx) / glow_rx;
                let dist = (dx * dx + dy2).sqrt();
                let glow = ((1.0 - dist).max(0.0)).powi(2) * 0.14;
                let (r, g, b) = if glow > 0.001 {
                    lerp_rgb(base, PINK, glow)
                } else {
                    base
                };
                let i = (row + x) * 4;
                px[i] = b;
                px[i + 1] = g;
                px[i + 2] = r;
                px[i + 3] = 255;
            }
        }
        self.cached_bg = self.px().to_vec();
    }

    #[allow(dead_code)]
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
        let mut hits = Vec::with_capacity(96);
        let bg = self.cached_bg.clone();
        self.px().copy_from_slice(&bg);

        let k = (self.w as f32 / BASE_W as f32).min(self.h as f32 / BASE_H as f32);
        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let modal_open = ui.picker.is_some()
            || ui.pending_shader_warning.is_some()
            || ui.setup_guide.is_some()
            || ui.shader_cache_modal_open
            || (ui.update_popup_open && matches!(ui.update_state, crate::updater::UpdateState::Available(_)));
        let mod_warn_open = !modal_open && ui.tab == Tab::Mods && !ui.mod_warning_accepted;
        let card_r = s(4.0);
        let tag_r = s(3.0);

        // ============================================== 1. Top Brand Bar (`HURRICANE | VICE`)
        let top_bar_h = s(44.0);
        let accent_top = s(2.2).max(2.0);
        self.fill(0.0, 0.0, fw, top_bar_h, BAR_TOP, 0.99);
        self.fill_grad_h(0.0, 0.0, fw, accent_top, (PINK, 1.0), (PEACH, 1.0));
        self.fill(0.0, top_bar_h - one, fw, top_bar_h, BORDER_SUBTLE, 1.0);

        let head_mid = accent_top + (top_bar_h - accent_top) * 0.5;
        let icon_r = s(8.5);
        let brand_pad = s(16.0);
        self.draw_swirl_icon(brand_pad + icon_r, head_mid, icon_r);

        let title_x = brand_pad + icon_r * 2.0 + s(9.0);
        let title_font = (HEAD_FACE, px(19.5), 700);
        self.text(title_x, head_mid, "HURRICANE", title_font, WHITE);
        let h_w = self.width("HURRICANE", title_font);

        let div_x = title_x + h_w + s(8.0);
        self.fill(div_x, head_mid - s(7.0), div_x + s(1.8).max(1.0), head_mid + s(7.0), PINK, 0.95);
        let vice_x = div_x + s(10.0);
        self.text(vice_x, head_mid, "VICE", title_font, WHITE);
        let v_w = self.width("VICE", title_font);

        // Crisp 3px version tag (`v94`)
        let ver_txt = short_version_tag(BUILD_TAG);
        let ver_font = (HEAD_FACE, px(12.0), 700);
        let ver_tw = self.width(&ver_txt, ver_font);
        let vx0 = vice_x + v_w + s(10.0);
        let vx1 = vx0 + ver_tw + s(14.0);
        let vh = s(19.0);
        let vy0 = head_mid - vh * 0.5;
        self.rounded_rect(vx0, vy0, vx1, vy0 + vh, tag_r, PILL_BG, 0.98);
        self.rounded_outline(vx0, vy0, vx1, vy0 + vh, tag_r, one, BORDER_HOVER, 0.95);
        self.text_center((vx0 + vx1) * 0.5, head_mid, &ver_txt, ver_font, PEACH);

        let left_end = vx1 + s(12.0);

        // Right-aligned status / NVIDIA heap / update indicator + concise hardware readout
        let right_pad = s(18.0);
        let pill_font = (BODY_FACE, px(11.5), 600);
        let upd_avail = matches!(ui.update_state, crate::updater::UpdateState::Available(_));
        let (st_txt, st_bg, st_rim, st_dot, st_fg, st_act, st_boxed) = match ui.heap_status {
            HeapStatus::Low(_) => {
                let act = Action::OpenSetupGuide(RowId::SetupVendorRuntime);
                let hov = !modal_open && ui.hover_action == Some(act);
                (
                    ui.heap_status.pill_text(hw.vendor),
                    WARN_BG,
                    PINK,
                    PINK,
                    if hov { WHITE } else { PEACH },
                    Some(act),
                    true,
                )
            }
            _ if upd_avail => {
                let hov = !modal_open && ui.hover_action == Some(Action::OpenUpdateTab);
                (
                    "Update Ready".to_owned(),
                    MINT_BG,
                    MINT,
                    MINT,
                    if hov { WHITE } else { MINT },
                    Some(Action::OpenUpdateTab),
                    true,
                )
            }
            _ => ("Ready".to_owned(), MINT_BG, MINT, MINT, MINT, None, false),
        };
        let st_hov = st_act.is_some() && !modal_open && ui.hover_action == st_act;
        let st_tw = self.width(&st_txt, pill_font);
        let st_x1 = fw - right_pad;
        let st_x0 = if st_boxed { st_x1 - st_tw - s(24.0) } else { st_x1 - st_tw - s(14.0) };
        let st_h = s(22.0);
        let st_y0 = head_mid - st_h * 0.5;
        if st_boxed {
            self.rounded_rect(st_x0, st_y0, st_x1, st_y0 + st_h, tag_r, st_bg, 0.96);
            self.rounded_outline(st_x0, st_y0, st_x1, st_y0 + st_h, tag_r, one, st_rim, if st_hov { 0.95 } else { 0.65 });
            self.circle(st_x0 + s(9.5), head_mid, s(2.8), st_dot, 0.98);
            self.text(st_x0 + s(16.5), head_mid, &st_txt, pill_font, st_fg);
        } else {
            self.circle(st_x0 + s(3.5), head_mid, s(3.0), st_dot, 0.98);
            self.text(st_x0 + s(11.0), head_mid, &st_txt, pill_font, st_fg);
        }
        if let Some(act) = st_act
            && !modal_open
        {
            hits.push(HitRect {
                x0: st_x0,
                y0: st_y0 - s(2.0),
                x1: st_x1,
                y1: st_y0 + st_h + s(2.0),
                action: act,
                row_idx: None,
            });
        }

        let hw_short = hw.compact_chip();
        let hw_font = (BODY_FACE, px(11.5), 400);
        let hw_room = st_x0 - s(16.0) - left_end;
        if hw_room >= s(72.0) {
            let hw_fit = self.fitted(&hw_short, hw_font, hw_room);
            self.text_right(st_x0 - s(16.0), head_mid, &hw_fit, hw_font, LILAC);
        }

        // ============================================== 2. Left Sidebar Navigation Rail
        let rail_w = s(220.0).clamp(s(182.0), fw * 0.25);
        self.fill(0.0, top_bar_h, rail_w, fh, RAIL_BG, 0.99);
        self.fill(rail_w - one, top_bar_h, rail_w, fh, BORDER_SUBTLE, 1.0);

        let nav_lbl_font = (BODY_FACE, px(10.5), 700);
        self.text(s(16.0), top_bar_h + s(20.0), "MENU", nav_lbl_font, DIM);

        let nav_y0 = top_bar_h + s(34.0);
        let nav_h = s(38.0);
        let nav_gap = s(2.0);
        let nav_font = (BODY_FACE, px(13.0), 600);
        let tag_font = (BODY_FACE, px(10.5), 700);
        let visible_tabs = Tab::visible_tabs(cfg.advanced_info);

        for (idx, tab) in visible_tabs.iter().copied().enumerate() {
            let ty0 = nav_y0 + idx as f32 * (nav_h + nav_gap);
            let ty1 = ty0 + nav_h;
            let tmid = (ty0 + ty1) * 0.5;
            let active = ui.tab == tab;
            let hovered = !modal_open && ui.hover_action == Some(Action::SelectTab(tab));

            if active {
                self.fill_grad_h(0.0, ty0, rail_w - one, ty1, (PINK, 0.18), (PINK, 0.02));
                self.fill(0.0, ty0, s(2.8).max(2.0), ty1, PINK_HOVER, 1.0);
            } else if hovered {
                self.fill(0.0, ty0, rail_w - one, ty1, WHITE, 0.04);
            }

            let fg_col = if active { WHITE } else if hovered { BODY_TEXT } else { LILAC };
            self.draw_nav_icon(tab, s(23.0), tmid, s(13.0), if active { PINK_HOVER } else { fg_col });
            self.text(s(39.0), tmid, tab.label(), nav_font, fg_col);

            // Right-side contextual tag on key sidebar tabs
            match tab {
                Tab::Graphics => {
                    let g_tag = match cfg.graphics_mode {
                        GraphicsMode::SeriesS => "SS",
                        GraphicsMode::SeriesX => "SX",
                        GraphicsMode::Custom => match cfg.graphics_preset {
                            GraphicsPreset::Potato => "POT",
                            GraphicsPreset::Low => "LOW",
                            GraphicsPreset::Medium => "MED",
                            GraphicsPreset::High => "HI",
                            GraphicsPreset::Ultra => "ULT",
                            GraphicsPreset::Custom => "PC",
                        },
                    };
                    let tw = self.width(g_tag, tag_font) + s(12.0);
                    let bx1 = rail_w - s(12.0);
                    let bx0 = bx1 - tw;
                    let bh = s(18.0);
                    self.rounded_rect(bx0, tmid - bh * 0.5, bx1, tmid + bh * 0.5, tag_r, PILL_BG, 0.98);
                    self.rounded_outline(bx0, tmid - bh * 0.5, bx1, tmid + bh * 0.5, tag_r, one, BORDER_HOVER, 0.9);
                    self.text_center((bx0 + bx1) * 0.5, tmid, g_tag, tag_font, PEACH);
                }
                Tab::Mods => {
                    let enabled_n = cfg.mods.iter().filter(|m| m.enabled).count();
                    let m_tag = format!("{}", enabled_n);
                    let tw = self.width(&m_tag, tag_font) + s(12.0);
                    let bx1 = rail_w - s(12.0);
                    let bx0 = bx1 - tw;
                    let bh = s(18.0);
                    let (bg, rim, fg) = if enabled_n > 0 {
                        (MINT_BG, (0x21, 0x5E, 0x48), MINT)
                    } else {
                        (PILL_BG, BORDER_SUBTLE, DIM)
                    };
                    self.rounded_rect(bx0, tmid - bh * 0.5, bx1, tmid + bh * 0.5, tag_r, bg, 0.98);
                    self.rounded_outline(bx0, tmid - bh * 0.5, bx1, tmid + bh * 0.5, tag_r, one, rim, 0.95);
                    self.text_center((bx0 + bx1) * 0.5, tmid, &m_tag, tag_font, fg);
                }
                Tab::Builds if matches!(ui.update_state, crate::updater::UpdateState::Available(_)) => {
                    let u_tag = "NEW";
                    let tw = self.width(u_tag, tag_font) + s(12.0);
                    let bx1 = rail_w - s(12.0);
                    let bx0 = bx1 - tw;
                    let bh = s(18.0);
                    self.rounded_rect(bx0, tmid - bh * 0.5, bx1, tmid + bh * 0.5, tag_r, MINT_BG, 0.98);
                    self.rounded_outline(bx0, tmid - bh * 0.5, bx1, tmid + bh * 0.5, tag_r, one, MINT, 0.7);
                    self.text_center((bx0 + bx1) * 0.5, tmid, u_tag, tag_font, MINT);
                }
                Tab::Setup => {
                    let (setup_lvl, _, _) = ui.setup_report.overall_summary(cfg, hw, ui.heap_status);
                    let dot_col = match setup_lvl {
                        crate::setup::CheckLevel::Ok => MINT,
                        crate::setup::CheckLevel::Warn => AMBER,
                        crate::setup::CheckLevel::Fix => WARN_RED,
                        crate::setup::CheckLevel::Checking => LILAC,
                    };
                    self.circle(rail_w - s(18.0), tmid, s(3.4), dot_col, 0.98);
                }
                _ => {}
            }

            if !modal_open {
                hits.push(HitRect {
                    x0: 0.0,
                    y0: ty0,
                    x1: rail_w - one,
                    y1: ty1,
                    action: Action::SelectTab(tab),
                    row_idx: None,
                });
            }
        }

        // Pinned bottom of Left Sidebar: Harmonized Fluxer Support Card + Folder / Play.log / Credits
        let pad_s = s(12.0);
        let cred_h = s(24.0);
        let cred_y1 = fh - s(10.0);
        let cred_y0 = cred_y1 - cred_h;
        let util_h = s(28.0);
        let util_y1 = cred_y0 - s(6.0);
        let util_y0 = util_y1 - util_h;
        let flux_h = s(52.0);
        let flux_y1 = util_y0 - s(8.0);
        let flux_y0 = flux_y1 - flux_h;

        // 2a. Harmonized FLUXER SUPPORT card (impossible to miss, matches Hurricane palette!)
        let fx0 = pad_s;
        let fx1 = rail_w - pad_s;
        let sup_hov = !modal_open && ui.hover_action == Some(Action::OpenSupport);
        self.rounded_rect_grad_h(
            fx0,
            flux_y0,
            fx1,
            flux_y1,
            card_r,
            if sup_hov { TAB_ACTIVE } else { FLUXER_L },
            if sup_hov { ROW_SEL_L } else { FLUXER_R },
            0.98,
        );
        self.rounded_outline(
            fx0,
            flux_y0,
            fx1,
            flux_y1,
            card_r,
            one,
            if sup_hov { PINK_HOVER } else { FLUXER_RIM },
            0.95,
        );
        self.fill_grad_y_clipped(
            fx0,
            flux_y0,
            fx0 + s(3.2).max(2.0),
            flux_y1,
            (fx0, flux_y0, fx1, flux_y1, card_r),
            PINK_HOVER,
            PINK,
            1.0,
        );
        let f_box = s(26.0);
        let f_bx0 = fx0 + s(11.0);
        let f_by0 = (flux_y0 + flux_y1 - f_box) * 0.5;
        self.rounded_rect(f_bx0, f_by0, f_bx0 + f_box, f_by0 + f_box, tag_r, PILL_BG, 0.96);
        self.rounded_outline(f_bx0, f_by0, f_bx0 + f_box, f_by0 + f_box, tag_r, one, PINK, 0.72);
        self.text_center(f_bx0 + f_box * 0.5, f_by0 + f_box * 0.5, "F", (HEAD_FACE, px(15.0), 700), PEACH);

        let f_tx = f_bx0 + f_box + s(9.0);
        let f_mid = (flux_y0 + flux_y1) * 0.5;
        self.text(f_tx, f_mid - s(7.5), "Fluxer Support", (BODY_FACE, px(12.5), 700), WHITE);
        let url_fit = self.fitted("fluxer.gg/q9FQZZRX", (BODY_FACE, px(10.5), 400), (fx1 - f_tx - s(18.0)).max(s(40.0)));
        self.text(f_tx, f_mid + s(8.0), &url_fit, (BODY_FACE, px(10.5), 400), LILAC);
        self.chevron(fx1 - s(11.0), f_mid, s(8.0), 1.0, PINK_HOVER, 0.96);
        if !modal_open {
            hits.push(HitRect {
                x0: fx0,
                y0: flux_y0,
                x1: fx1,
                y1: flux_y1,
                action: Action::OpenSupport,
                row_idx: None,
            });
        }

        // 2b. Compact 2-column Folder & Play.log utility buttons
        let ugap = s(6.0);
        let uw = (fx1 - fx0 - ugap) * 0.5;
        for (i, (lbl, act)) in [("Folder", Action::OpenRoot), ("Play.log", Action::ViewPlayLog)]
            .into_iter()
            .enumerate()
        {
            let ux0 = fx0 + i as f32 * (uw + ugap);
            let ux1 = ux0 + uw;
            let hov = !modal_open && ui.hover_action == Some(act);
            self.rounded_rect(ux0, util_y0, ux1, util_y1, card_r, if hov { ELEV_BG } else { CARD_TOP }, 0.96);
            self.rounded_outline(ux0, util_y0, ux1, util_y1, card_r, one, if hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);
            self.text_center((ux0 + ux1) * 0.5, (util_y0 + util_y1) * 0.5, lbl, (BODY_FACE, px(11.5), 600), if hov { WHITE } else { BODY_TEXT });
            if !modal_open {
                hits.push(HitRect {
                    x0: ux0,
                    y0: util_y0,
                    x1: ux1,
                    y1: util_y1,
                    action: act,
                    row_idx: None,
                });
            }
        }

        // 2c. Quiet Credits & License link at bottom of rail
        let is_credits_tab = ui.tab == Tab::Credits;
        let cred_hov = !modal_open && ui.hover_action == Some(Action::SelectTab(Tab::Credits));
        if is_credits_tab || cred_hov {
            self.rounded_rect(fx0, cred_y0, fx1, cred_y1, tag_r, ELEV_BG, 0.92);
        }
        self.text_center(
            (fx0 + fx1) * 0.5,
            (cred_y0 + cred_y1) * 0.5,
            "Credits & License",
            (BODY_FACE, px(11.0), 400),
            if is_credits_tab || cred_hov { PEACH } else { DIM },
        );
        if !modal_open {
            hits.push(HitRect {
                x0: fx0,
                y0: cred_y0,
                x1: fx1,
                y1: cred_y1,
                action: Action::SelectTab(Tab::Credits),
                row_idx: None,
            });
        }

        // ============================================== 3. Workspace + Bottom Launch Bar bounds
        let foot_h = s(56.0);
        let foot_y0 = fh - foot_h;
        let ws_pad = s(20.0);
        let ws_x0 = rail_w + ws_pad;
        let ws_x1 = fw - ws_pad;
        let ws_w = (ws_x1 - ws_x0).max(s(360.0));
        let ws_y0 = top_bar_h + s(18.0);
        let ws_y1 = foot_y0 - s(14.0);
        let accent_h = s(2.2).max(2.0);

        match ui.tab {
            Tab::Play => {
                self.paint_play_tab(ws_x0, ws_y0, ws_x1, ws_y1, cfg, hw, ui, k, modal_open, &mut hits);
            }
            Tab::Graphics => {
                self.paint_graphics_tab(ws_x0, ws_y0, ws_x1, ws_y1, cfg, hw, ui, k, modal_open, &mut hits);
            }
            Tab::Mods => {
                self.paint_mod_browser(ws_x0, ws_y0, ws_x1, ws_y1, cfg, ui, k, modal_open || mod_warn_open, &mut hits);
                if mod_warn_open {
                    self.paint_mod_warning_modal(rail_w, top_bar_h, fw, foot_y0, ui, k, &mut hits);
                }
            }
            Tab::Builds => {
                self.paint_updates_tab(ws_x0, ws_y0, ws_x1, ws_y1, cfg, ui, k, modal_open, &mut hits);
            }
            Tab::Setup => {
                self.paint_setup_tab(ws_x0, ws_y0, ws_x1, ws_y1, cfg, hw, ui, k, modal_open, &mut hits);
            }
            Tab::Credits => {
                self.paint_credits_tab(ws_x0, ws_y0, ws_x1, ws_y1, ui, k, modal_open, &mut hits);
            }
            Tab::Advanced => {
        let body_y0 = ws_y0;
        let body_y1 = ws_y1;
        let gutter = s(14.0);

        let left_x0 = ws_x0;
        let left_w = ((ws_w - gutter) * 0.58).max(s(260.0));
        let left_x1 = left_x0 + left_w;
        let right_x0 = left_x1 + gutter;
        let right_x1 = ws_x1;
        let right_w = (right_x1 - right_x0).max(s(180.0));

        // Left Card (`4px` precision corners, subtle hairline border, thin rose top cap).
        let list_hdr_h = s(32.0);
        self.rounded_rect_grad_y(left_x0, body_y0, left_x1, body_y1, card_r, CARD_TOP, CARD_BOT, 0.97);
        self.rounded_outline(left_x0, body_y0, left_x1, body_y1, card_r, one, BORDER_SUBTLE, 1.0);
        self.fill_top_accent_clipped(left_x0, body_y0, left_x1, body_y1, card_r, accent_h, PINK, PEACH, 0.95);

        let sec_font = (HEAD_FACE, px(14.0), 700);
        let sec_title = match ui.tab {
            Tab::Play => "QUICK SETTINGS",
            Tab::Graphics => "DISPLAY, UPSCALING & FRAME GENERATION",
            Tab::Setup => "PC SETUP & SYSTEM HEALTH CHECKS",
            Tab::Builds => "UPDATES, SAVES & SHADER CACHE",
            Tab::Mods => "MOD BROWSER",
            Tab::Advanced => "ADVANCED ENGINE, AUDIO & BUILD TOOLS",
            Tab::Credits => "COMMUNITY CREDITS & ATTRIBUTION",
        };
        let rows = rows_for_tab_all(
            ui.tab,
            cfg,
            hw,
            &ui.update_state,
            ui.heap_status,
            &ui.setup_report,
            &ui.mod_catalog,
            ui.mod_busy.as_deref(),
        );
        let selected_idx = ui.selected.min(rows.len().saturating_sub(1));

        let hdr_mid = body_y0 + accent_h + (list_hdr_h - accent_h) * 0.52;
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

        // Inset rows inside the Left Obsidian Card (scrollable when row count exceeds visible budget)
        let list_y0 = body_y0 + list_hdr_h + s(2.0);
        let card_foot_h = if matches!(ui.tab, Tab::Mods | Tab::Setup) { s(42.0) } else { s(30.0) };
        let list_avail_h = (body_y1 - list_y0 - card_foot_h - s(4.0)).max(s(120.0));
        let min_row_h = s(34.0);
        let max_visible = ((list_avail_h / min_row_h).floor() as usize).max(1);
        let needs_scroll = rows.len() > max_visible;
        let visible_count = if needs_scroll { max_visible } else { rows.len().max(1) };
        let row_h = if rows.is_empty() {
            s(44.0)
        } else {
            s(44.0).min(list_avail_h / visible_count as f32).max(min_row_h)
        };
        let max_scroll = rows.len().saturating_sub(visible_count);
        let scroll = ui.list_scroll.min(max_scroll);
        self.list_max_scroll = max_scroll;
        self.list_visible_rows = visible_count;

        let lbl_font = (BODY_FACE, px(14.0), 400);
        let lbl_bold = (BODY_FACE, px(14.0), 600);
        let val_font = (BODY_FACE, px(13.5), 600);
        let val_sub_font = (BODY_FACE, px(12.5), 400);
        let small_font = (HEAD_FACE, px(12.5), 700);

        let rx_in0 = left_x0 + s(12.0);
        let rx_in1 = left_x1 - if needs_scroll { s(19.0) } else { s(12.0) };
        let row_r = s(6.5);
        let mut ry = list_y0;
        for (i, row) in rows.iter().enumerate().skip(scroll).take(visible_count) {
            if ry + row_h > body_y1 - card_foot_h + 1.0 {
                break;
            }
            let active = i == selected_idx;
            let hovered = !modal_open && ui.hover_row == Some(i);
            let rmid = ry + row_h * 0.5;
            let inset_y0 = ry + s(1.5);
            let inset_y1 = ry + row_h - s(1.5);

            if active {
                // Elevated dark-violet studio highlight row with 4px coral->peach left bar & rose rim.
                self.rounded_rect_grad_h(rx_in0, inset_y0, rx_in1, inset_y1, row_r, ROW_SEL_L, ROW_SEL_R, 0.97);
                self.rounded_outline(rx_in0, inset_y0, rx_in1, inset_y1, row_r, one, PINK, 0.56);
                self.fill_grad_y_clipped(
                    rx_in0,
                    inset_y0,
                    rx_in0 + s(3.8).max(2.5),
                    inset_y1,
                    (rx_in0, inset_y0, rx_in1, inset_y1, row_r),
                    PINK,
                    PEACH,
                    1.0,
                );
            } else if hovered {
                self.rounded_rect(rx_in0, inset_y0, rx_in1, inset_y1, row_r, ROW_HOV, 0.88);
                self.rounded_outline(rx_in0, inset_y0, rx_in1, inset_y1, row_r, one, WHITE, 0.14);
            } else {
                self.fill(rx_in0 + s(4.0), ry + row_h - one, rx_in1 - s(4.0), ry + row_h, WHITE, 0.07);
            }

            let rfont = if active { lbl_bold } else { lbl_font };
            let ink = if active { WHITE } else { BODY_TEXT };
            let val_ink = if active { WHITE } else { BODY_TEXT };
            let arrow_ink = if active { PINK } else { LILAC };
            let lbl_x = rx_in0 + s(14.0);

            match &row.kind {
                RowKind::Toggle(on) => {
                    let pill_w = s(38.0);
                    let pill_h = s(19.0);
                    let px1 = rx_in1 - s(12.0);
                    let px0 = px1 - pill_w;
                    let py0 = rmid - pill_h * 0.5;
                    if *on {
                        self.rounded_rect_grad_h(px0, py0, px1, py0 + pill_h, pill_h * 0.5, PINK, PEACH, 1.0);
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
                RowKind::ModToggle { enabled: on, missing_dep, uninstall_idx } => {
                    let pill_w = s(38.0);
                    let pill_h = s(19.0);
                    let px1 = rx_in1 - s(12.0);
                    let px0 = px1 - pill_w;
                    let py0 = rmid - pill_h * 0.5;
                    if *on {
                        self.rounded_rect_grad_h(px0, py0, px1, py0 + pill_h, pill_h * 0.5, PINK, PEACH, 1.0);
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
                    let state_right = px0 - s(9.0);
                    self.text_right(state_right, rmid, state_str, val_font, state_ink);

                    // Subtle compact REMOVE button to the left of On/Off state.
                    let rm_act = Action::UninstallMod(*uninstall_idx);
                    let rm_font = (HEAD_FACE, px(11.0), 700);
                    let rm_w = (self.width("REMOVE", rm_font) + s(14.0)).max(s(54.0));
                    let rm_h = s(20.0).min(row_h - s(10.0));
                    let rm_x1 = state_right - state_w - s(10.0);
                    let rm_x0 = rm_x1 - rm_w;
                    let rm_y0 = rmid - rm_h * 0.5;
                    let rm_hov = !modal_open && ui.hover_action == Some(rm_act);
                    self.rounded_rect(rm_x0, rm_y0, rm_x1, rm_y0 + rm_h, s(4.5), if rm_hov { WARN_BG } else { RECESS_BG }, 0.96);
                    self.rounded_outline(rm_x0, rm_y0, rm_x1, rm_y0 + rm_h, s(4.5), one, if rm_hov { WARN_RED } else { WHITE }, if rm_hov { 0.85 } else { 0.18 });
                    self.text_center((rm_x0 + rm_x1) * 0.5, rmid, "REMOVE", rm_font, if rm_hov { WARN_RED } else { LILAC });

                    // Optional amber MISSING DEP badge inline beside mod name.
                    let bdg_font = (HEAD_FACE, px(10.5), 700);
                    let bdg_extra = missing_dep
                        .as_deref()
                        .map(|b| self.width(b, bdg_font) + s(20.0))
                        .unwrap_or(0.0);
                    let lbl_max = (rm_x0 - lbl_x - bdg_extra - s(12.0)).max(s(70.0));
                    let lbl_fit = self.fitted(&row.label, rfont, lbl_max);
                    let lbl_draw_w = self.width(&lbl_fit, rfont);
                    self.text(lbl_x, rmid, &lbl_fit, rfont, ink);
                    if let Some(bdg) = missing_dep.as_deref() {
                        let bw = self.width(bdg, bdg_font) + s(12.0);
                        let bh = s(17.0).min(row_h - s(10.0));
                        let bx0 = lbl_x + lbl_draw_w + s(8.0);
                        let bx1 = (bx0 + bw).min(rm_x0 - s(6.0));
                        if bx1 > bx0 + s(24.0) {
                            let by0 = rmid - bh * 0.5;
                            self.rounded_rect(bx0, by0, bx1, by0 + bh, s(4.0), AMBER_BG, 0.98);
                            self.rounded_outline(bx0, by0, bx1, by0 + bh, s(4.0), one, AMBER, 0.65);
                            let bfit = self.fitted(bdg, bdg_font, (bx1 - bx0 - s(6.0)).max(s(16.0)));
                            self.text_center((bx0 + bx1) * 0.5, rmid, &bfit, bdg_font, AMBER);
                        }
                    }

                    if !modal_open {
                        // Push REMOVE hit FIRST so click/hover resolves to REMOVE before row toggle.
                        hits.push(HitRect {
                            x0: rm_x0,
                            y0: rm_y0 - s(2.0),
                            x1: rm_x1,
                            y1: rm_y0 + rm_h + s(2.0),
                            action: rm_act,
                            row_idx: Some(i),
                        });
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
                        if open_hov {
                            self.rounded_rect_grad_h(open_x0, by0, open_x1, by1, s(5.0), PINK, PEACH, 0.98);
                            self.chevron_v((open_x0 + open_x1) * 0.5, rmid, s(7.5), 1.0, SELECT_INK, 0.96);
                        } else {
                            let (obg, orim, orim_a, ofg) = if active {
                                (PILL_BG, PINK, 0.62, PINK)
                            } else {
                                (RECESS_BG, WHITE, 0.16, LILAC)
                            };
                            self.rounded_rect(open_x0, by0, open_x1, by1, s(5.0), obg, 0.96);
                            self.rounded_outline(open_x0, by0, open_x1, by1, s(5.0), one, orim, orim_a);
                            self.chevron_v((open_x0 + open_x1) * 0.5, rmid, s(7.5), 1.0, ofg, 0.96);
                        }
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
                        self.rounded_rect_grad_h(bx0, by0, bx1, by1, s(5.5), PINK, PEACH, 0.98);
                        self.text_center((bx0 + bx1) * 0.5, rmid, "BROWSE", small_font, SELECT_INK);
                    } else {
                        self.rounded_rect(bx0, by0, bx1, by1, s(5.5), if active { PILL_BG } else { RECESS_BG }, 0.96);
                        self.rounded_outline(bx0, by0, bx1, by1, s(5.5), one, PINK, if active { 0.80 } else { 0.52 });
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
                        self.rounded_rect_grad_h(bx0, by0, bx1, by1, s(5.5), PINK, PEACH, 0.98);
                        self.text_center((bx0 + bx1) * 0.5, rmid, button, small_font, SELECT_INK);
                    } else {
                        self.rounded_rect(bx0, by0, bx1, by1, s(5.5), if active { PILL_BG } else { RECESS_BG }, 0.96);
                        self.rounded_outline(bx0, by0, bx1, by1, s(5.5), one, PINK, if active { 0.80 } else { 0.52 });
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
                            self.rounded_rect_grad_h(bx0, by0, bx1, by1, s(5.5), PINK, PEACH, 0.98);
                            self.text_center((bx0 + bx1) * 0.5, rmid, btn_lbl, small_font, SELECT_INK);
                        } else {
                            self.rounded_rect(bx0, by0, bx1, by1, s(5.5), if active { PILL_BG } else { RECESS_BG }, 0.96);
                            self.rounded_outline(bx0, by0, bx1, by1, s(5.5), one, dot_col, if active { 0.85 } else { 0.60 });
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
                    self.rounded_rect(bx0, by0, bx1, by0 + bdg_h, s(4.5), bdg_bg, 0.98);
                    self.rounded_outline(bx0, by0, bx1, by0 + bdg_h, s(4.5), one, bdg_fg, 0.58);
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

        if needs_scroll && max_scroll > 0 {
            let sb_x0 = left_x1 - s(10.0);
            let sb_x1 = left_x1 - s(6.5);
            let sb_y0 = list_y0 + s(4.0);
            let sb_y1 = body_y1 - card_foot_h - s(6.0);
            let sb_h = (sb_y1 - sb_y0).max(s(24.0));
            self.round_pill(sb_x0, sb_y0, sb_x1, sb_y1, WHITE, 0.10);
            let thumb_h = (sb_h * (visible_count as f32 / rows.len() as f32)).clamp(s(22.0), sb_h);
            let frac = scroll as f32 / max_scroll as f32;
            let ty0 = sb_y0 + (sb_h - thumb_h) * frac;
            self.round_pill(sb_x0, ty0, sb_x1, ty0 + thumb_h, PINK, 0.78);
        }

        // Left Card bottom strip (quiet Studio navigation footer, or Mod Manager bar on Mods tab).
        let lfoot_y0 = body_y1 - card_foot_h;
        self.fill(left_x0 + s(12.0), lfoot_y0, left_x1 - s(12.0), lfoot_y0 + one, WHITE, 0.09);
        let lfoot_mid = (lfoot_y0 + body_y1) * 0.5;
        if ui.tab == Tab::Mods {
            let ry0 = lfoot_y0 + s(7.0);
            let ry1 = body_y1 - s(7.0);
            let gap = s(6.0);

            // 1. INSTALL MOD (.zip / .asi / .dll picker)
            let ix0 = left_x0 + s(12.0);
            let ix1 = ix0 + s(96.0);
            let ihov = !modal_open && ui.hover_action == Some(Action::InstallModFile);
            if ihov {
                self.rounded_rect_grad_h(ix0, ry0, ix1, ry1, s(5.5), PINK, PEACH, 0.98);
                self.text_center((ix0 + ix1) * 0.5, (ry0 + ry1) * 0.5, "INSTALL MOD", small_font, SELECT_INK);
            } else {
                self.rounded_rect(ix0, ry0, ix1, ry1, s(5.5), PILL_BG, 0.96);
                self.rounded_outline(ix0, ry0, ix1, ry1, s(5.5), one, PINK, 0.68);
                self.text_center((ix0 + ix1) * 0.5, (ry0 + ry1) * 0.5, "INSTALL MOD", small_font, PINK_LIGHT);
            }
            if !modal_open {
                hits.push(HitRect {
                    x0: ix0,
                    y0: ry0,
                    x1: ix1,
                    y1: ry1,
                    action: Action::InstallModFile,
                    row_idx: None,
                });
            }

            // 2. REFRESH
            let rx0 = ix1 + gap;
            let rx1 = rx0 + s(74.0);
            let hov = !modal_open && ui.hover_action == Some(Action::RefreshMods);
            self.rounded_rect(rx0, ry0, rx1, ry1, s(5.5), if hov { TAB_ACTIVE } else { PILL_BG }, 0.96);
            self.rounded_outline(rx0, ry0, rx1, ry1, s(5.5), one, if hov { PINK } else { WHITE }, if hov { 0.85 } else { 0.22 });
            self.text_center((rx0 + rx1) * 0.5, (ry0 + ry1) * 0.5, "REFRESH", small_font, if hov { PINK } else { WHITE });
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

            // 3. OPEN MODS
            let ox0 = rx1 + gap;
            let ox1 = ox0 + s(84.0);
            let ohov = !modal_open && ui.hover_action == Some(Action::OpenMods);
            self.rounded_rect(ox0, ry0, ox1, ry1, s(5.5), if ohov { TAB_ACTIVE } else { PILL_BG }, 0.96);
            self.rounded_outline(ox0, ry0, ox1, ry1, s(5.5), one, if ohov { PINK } else { WHITE }, if ohov { 0.85 } else { 0.22 });
            self.text_center((ox0 + ox1) * 0.5, (ry0 + ry1) * 0.5, "OPEN MODS", small_font, if ohov { PINK } else { WHITE });
            if !modal_open {
                hits.push(HitRect {
                    x0: ox0,
                    y0: ry0,
                    x1: ox1,
                    y1: ry1,
                    action: Action::OpenMods,
                    row_idx: None,
                });
            }

            // 4. Optional FIX DEPS button whenever any installed .asi mod is missing a PE-imported runtime
            let missing_deps = cfg.missing_mod_deps();
            let mut status_x = ox1 + s(12.0);
            if !missing_deps.is_empty() {
                let fx0 = ox1 + gap;
                let fx1 = fx0 + s(76.0);
                let fhov = !modal_open && ui.hover_action == Some(Action::FixMissingModDeps);
                self.rounded_rect(fx0, ry0, fx1, ry1, s(5.5), if fhov { AMBER } else { AMBER_BG }, 0.96);
                self.rounded_outline(fx0, ry0, fx1, ry1, s(5.5), one, AMBER, 0.85);
                self.text_center((fx0 + fx1) * 0.5, (ry0 + ry1) * 0.5, "FIX DEPS", small_font, if fhov { SELECT_INK } else { AMBER });
                if !modal_open {
                    hits.push(HitRect {
                        x0: fx0,
                        y0: ry0,
                        x1: fx1,
                        y1: ry1,
                        action: Action::FixMissingModDeps,
                        row_idx: None,
                    });
                }
                status_x = fx1 + s(10.0);
            }

            let status_budget = left_x1 - status_x - s(12.0);
            if status_budget >= s(64.0) {
                let (st_txt, st_col) = if let Some(ref busy) = ui.mod_busy {
                    (busy.clone(), AMBER)
                } else if !missing_deps.is_empty() {
                    (
                        format!(
                            "Missing {}",
                            missing_deps
                                .iter()
                                .map(|d| crate::mods::runtime_label(d))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        AMBER,
                    )
                } else {
                    let vh = if cfg.has_vice_hook { "ViceHook ✓" } else { "ViceHook —" };
                    let sh = if cfg.has_script_hook_vi { "ScriptHookVI ✓" } else { "ScriptHookVI —" };
                    (
                        format!("{vh} · {sh}"),
                        if cfg.has_vice_hook || cfg.has_script_hook_vi { MINT } else { LILAC },
                    )
                };
                let st_fit = self.fitted(&st_txt, val_sub_font, status_budget);
                self.text(status_x, lfoot_mid, &st_fit, val_sub_font, st_col);
            }
        } else if ui.tab == Tab::Setup {
            let rx0 = left_x0 + s(14.0);
            let ry0 = lfoot_y0 + s(7.0);
            let rx1 = rx0 + s(112.0);
            let ry1 = body_y1 - s(7.0);
            let hov = !modal_open && ui.hover_action == Some(Action::RescanPcSetup);
            self.rounded_rect(rx0, ry0, rx1, ry1, s(5.5), if hov { TAB_ACTIVE } else { PILL_BG }, 0.96);
            self.rounded_outline(rx0, ry0, rx1, ry1, s(5.5), one, if hov { PINK } else { WHITE }, if hov { 0.85 } else { 0.22 });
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

        // ========================================== 4. Right Column (Inspector + Summary)
        let cpad = s(14.0);
        let q_y0 = body_y1 + s(10.0);

        // Card 1: Setting Inspector (`4px` corners, hairline border)
        let ins_y0 = body_y0;
        let ins_h = if is_credits_tab {
            ((body_y1 - body_y0 - s(10.0)) * 0.56).max(s(190.0))
        } else {
            s(196.0).min((body_y1 - body_y0) * 0.46)
        };
        let ins_y1 = ins_y0 + ins_h;
        self.rounded_rect_grad_y(right_x0, ins_y0, right_x1, ins_y1, card_r, CARD_TOP, CARD_BOT, 0.97);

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
                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(5.0), b_bg, 0.96);
                self.rounded_outline(bx0, by0, bx1, by0 + bh, s(5.0), one, b_ink, 0.58);
                self.text_center((bx0 + bx1) * 0.5, title_mid, b_txt, bf, b_ink);
                title_room = (bx0 - (right_x0 + cpad) - s(12.0)).max(s(100.0));
            }
            let t_fit = self.fitted(&cur.desc_title, (HEAD_FACE, px(17.5), 700), title_room);
            self.text(right_x0 + cpad, title_mid, &t_fit, (HEAD_FACE, px(17.5), 700), WHITE);
            // Fading coral->peach signature rule under inspector title.
            self.fill_grad_h(
                right_x0 + cpad,
                ins_y0 + s(39.0),
                right_x1 - cpad,
                ins_y0 + s(39.0) + s(1.4).max(1.0),
                (PINK, 0.85),
                (PEACH, 0.0),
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

            // Rounded dark-glass Thermal & Hardware Impact Callout Box with clipped accent strip.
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
                let cal_r = s(6.0);
                self.rounded_rect(bx0, by0, bx1, by1, cal_r, CALLOUT_BG, 0.96);
                self.rounded_outline(bx0, by0, bx1, by1, cal_r, one, WHITE, 0.11);
                self.fill_grad_y_clipped(
                    bx0,
                    by0,
                    bx0 + s(3.4).max(2.0),
                    by1,
                    (bx0, by0, bx1, by1, cal_r),
                    accent,
                    accent,
                    0.98,
                );
                let imp_font = (HEAD_FACE, px(12.5), 700);
                let imp_fit = self.fitted(imp_txt, imp_font, (bx1 - bx0 - s(16.0)).max(s(40.0)));
                self.text(bx0 + s(10.0), (by0 + by1) * 0.5 + s(0.5), &imp_fit, imp_font, accent);
            }

            // Recessed bottom contextual hint bar clipped cleanly inside bottom card corners.
            self.fill_grad_y_clipped(
                right_x0,
                hint_y0,
                right_x1,
                ins_y1,
                (right_x0, ins_y0, right_x1, ins_y1, card_r),
                RECESS_BG,
                RECESS_BG,
                0.92,
            );
            self.fill(right_x0 + one, hint_y0, right_x1 - one, hint_y0 + one, WHITE, 0.09);
            let hint_txt = match &cur.kind {
                RowKind::Picker { count, .. } if *count > 0 => {
                    format!("▾ Click row or press Enter to open list ({count} options)  ·  ←/→ step")
                }
                RowKind::Picker { .. } => "No snapshots or entries available yet".to_owned(),
                RowKind::Toggle(_) => "Click row or press Enter to toggle On / Off".to_owned(),
                RowKind::ModToggle { .. } => "Click row to toggle On / Off  ·  Click REMOVE to uninstall cleanly".to_owned(),
                RowKind::Path { .. } => "Click row or BROWSE to pick your game directory".to_owned(),
                RowKind::ActionButton { button, .. } => format!("Click row or {button} button to run action"),
                RowKind::Info(_) if is_credits_tab => {
                    "Click or use ↑/↓ to browse community credits · Click JOIN / OPEN for links".to_owned()
                }
                RowKind::Info(_) => "Click INSTALL MOD, drop a .zip/.asi anywhere, or install a verified mod below".to_owned(),
                RowKind::HealthCheck { action: Some((btn, _)), .. } => format!("Press Enter or click {btn} to resolve, or click RE-SCAN PC"),
                RowKind::HealthCheck { action: None, .. } => "Use ↑ / ↓ to inspect each system check · Click RE-SCAN PC anytime".to_owned(),
            };
            let hint_fit = self.fitted(&hint_txt, (BODY_FACE, px(11.5), 400), right_w - cpad * 2.0);
            self.text(right_x0 + cpad, (hint_y0 + ins_y1) * 0.5, &hint_fit, (BODY_FACE, px(11.5), 400), PINK_LIGHT);
        }
        self.rounded_outline(right_x0, ins_y0, right_x1, ins_y1, card_r, one, BORDER_SUBTLE, 1.0);
        self.fill_top_accent_clipped(right_x0, ins_y0, right_x1, ins_y1, card_r, accent_h, PINK, PEACH, 0.95);

        // Card 2: System & Graphics Summary
        let card_y0 = ins_y1 + s(10.0);
        let card_y1 = (q_y0 - s(10.0)).max(card_y0 + s(70.0));
        self.rounded_rect_grad_y(right_x0, card_y0, right_x1, card_y1, card_r, CARD_TOP, CARD_BOT, 0.97);
        self.rounded_outline(right_x0, card_y0, right_x1, card_y1, card_r, one, BORDER_SUBTLE, 1.0);
        self.fill_top_accent_clipped(right_x0, card_y0, right_x1, card_y1, card_r, accent_h, PINK, PEACH, 0.85);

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
        self.rounded_rect(tier_x0, tier_y0, tier_x1, tier_y0 + tier_bh, s(5.0), MINT_BG, 0.96);
        self.rounded_outline(tier_x0, tier_y0, tier_x1, tier_y0 + tier_bh, s(5.0), one, MINT, 0.52);
        self.text_center((tier_x0 + tier_x1) * 0.5, card_hdr_mid, &tier_txt, tier_font, MINT);

        let c2_title_room = (tier_x0 - (right_x0 + cpad) - s(10.0)).max(s(80.0));
        let c2_fit = self.fitted(card2_title, (HEAD_FACE, px(15.0), 700), c2_title_room);
        self.text(right_x0 + cpad, card_hdr_mid, &c2_fit, (HEAD_FACE, px(15.0), 700), WHITE);
        self.fill_grad_h(
            right_x0 + cpad,
            card_y0 + s(36.0),
            right_x1 - cpad,
            card_y0 + s(36.0) + one,
            (PINK, 0.72),
            (PEACH, 0.0),
        );

        let enabled_mods = cfg.mods.iter().filter(|m| m.enabled).count();
        let cache_ready = if cfg.cache_pipelines_mb > 1 {
            format!("Ready ({} MB)", cfg.cache_pipelines_mb)
        } else if cfg.cache_pipelines_mb > 0 || cfg.cache_shaders_mb > 0 {
            "Ready".into()
        } else {
            "First Boot".into()
        };
        let pf_lvl = ui.setup_report.pagefile_level(hw);
        let (adv_commit_txt, adv_commit_col, adv_commit_act) = match pf_lvl {
            crate::setup::CheckLevel::Ok if hw.commit_ok() => (
                format!("{} GB OK · {cache_ready}", hw.commit_gb),
                MINT,
                None,
            ),
            crate::setup::CheckLevel::Ok => (
                format!("Auto ({} GB idle) · {cache_ready}", hw.commit_gb),
                MINT,
                None,
            ),
            crate::setup::CheckLevel::Warn => (
                format!("Low C: Space ({} GB) ▸", ui.setup_report.os_disk_free_gb),
                WARN_RED,
                Some(Action::JumpToSetupRow(RowId::SetupPagefile)),
            ),
            crate::setup::CheckLevel::Fix | crate::setup::CheckLevel::Checking => (
                format!("{} GB Fixed — Fix ▸", hw.commit_gb),
                WARN_RED,
                Some(Action::JumpToSetupRow(RowId::SetupPagefile)),
            ),
        };
        let (simple_mem_txt, simple_mem_col, simple_mem_act) = match pf_lvl {
            crate::setup::CheckLevel::Ok if hw.commit_ok() => (
                format!("{cache_ready} · {} GB RAM OK", hw.ram_gb),
                MINT,
                None,
            ),
            crate::setup::CheckLevel::Ok => (
                format!("{cache_ready} · Auto Virtual Mem OK"),
                MINT,
                None,
            ),
            crate::setup::CheckLevel::Warn => (
                format!("Low C: Space ({} GB) — Tip ▸", ui.setup_report.os_disk_free_gb),
                WARN_RED,
                Some(Action::JumpToSetupRow(RowId::SetupPagefile)),
            ),
            crate::setup::CheckLevel::Fix | crate::setup::CheckLevel::Checking => (
                format!("Low Virtual Mem ({} GB) — Fix ▸", hw.commit_gb),
                WARN_RED,
                Some(Action::JumpToSetupRow(RowId::SetupPagefile)),
            ),
        };
        let specs: Vec<(&str, String, Rgb, Option<Action>)> = if is_credits_tab {
            let short_ver = BUILD_TAG.strip_prefix("Hurricane-").unwrap_or(BUILD_TAG);
            vec![
                ("Maintainer", "Khameli0n".into(), WHITE, None),
                ("Engineering", format!("Google Gemini (Community Build · v1 → {short_ver})"), BODY_TEXT, None),
                ("Legal Safety", "Zero Game Files · Zero Copyrighted Art · No Donations".into(), MINT, None),
                ("Open License", "GPL-3.0-or-later · Full Upstream Attribution".into(), LILAC, None),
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
            let mips_lbl = match cfg.launch_kept_mips_mb(hw) {
                Some(mb) => format!("{mb} MB"),
                None => "Auto (DXGI)".to_owned(),
            };
            vec![
                ("GPU / Output", format!("{} ({:.0} GB) · {}", hw.vendor.label(), hw.vram_gb().round(), cfg.resolution_display_label(hw)), WHITE, None),
                ("Active Build", cfg.archived_builds.iter().find(|b| b.is_active).map(|b| b.label.clone()).unwrap_or_else(|| BUILD_TAG.to_owned()), WHITE, None),
                ("Mips / Workers", format!("{mips_lbl} · {} list / {} compile", plan.defer_threads, cfg.effective_preload_threads(hw)), BODY_TEXT, None),
                (fg_lbl, fg_val, fg_col, None),
                ("Commit / Cache", adv_commit_txt, adv_commit_col, adv_commit_act),
                ("Saves / Mods", format!("{} saves · {} mods", cfg.save_file_count, enabled_mods), if cfg.save_file_count > 0 { MINT } else { LILAC }, None),
            ]
        } else {
            let upsc_str = match cfg.upscaler.as_str() {
                "dlss" if hw.vendor == crate::hw::GpuVendor::Nvidia => format!("DLSS {} · FG {}", title_case(&cfg.upscaler_mode), cfg.frame_generation.to_ascii_uppercase()),
                "fsr" | "dlss" => format!("FSR {} · FG {}", title_case(&cfg.upscaler_mode), cfg.frame_generation.to_ascii_uppercase()),
                _ => "Console Scaler".to_owned(),
            };
            let res_exceeds = cfg.resolution_exceeds_monitor(hw);
            let res_col = if res_exceeds { WARN_RED } else { WHITE };
            let res_act = res_exceeds.then_some(Action::SelectTab(Tab::Graphics));
            let cap_lbl = if cfg.frame_rate == "default" {
                "Unlimited".to_owned()
            } else {
                format!("{} FPS", cfg.frame_rate)
            };
            let (ctrl_txt, ctrl_col, ctrl_act) = if !cfg.truekeys_enabled {
                ("Built-in Pad Emulation".into(), BODY_TEXT, None)
            } else if ui.setup_report.truekeys_bundled_ok || ui.setup_report.truekeys_external_ok {
                ("Native PC (TrueKeys)".into(), MINT, None)
            } else {
                (
                    "TrueKeys (Missing Files -> Fallback)".into(),
                    AMBER,
                    Some(Action::JumpToSetupRow(RowId::SetupControls)),
                )
            };
            vec![
                ("Resolution & Cap", format!("{} · {}", cfg.resolution_display_label(hw), cap_lbl), res_col, res_act),
                ("Upscaling & FG", upsc_str, BODY_TEXT, None),
                ("Quality Preset", cfg.graphics_preset.summary_label().into(), WHITE, None),
                ("Controls", ctrl_txt, ctrl_col, ctrl_act),
                ("Shaders & Memory", simple_mem_txt, simple_mem_col, simple_mem_act),
                ("Saves & Mods", format!("{} saves · {} mods", cfg.save_file_count, enabled_mods), if cfg.save_file_count > 0 { MINT } else { LILAC }, None),
            ]
        };

        // Recessed dark inner spec panel (exact match with F10 Studio OPTIONS recess panel!).
        let rec_x0 = right_x0 + cpad;
        let rec_x1 = right_x1 - cpad;
        let rec_y0 = card_y0 + s(44.0);
        let rec_y1 = (card_y1 - s(12.0)).max(rec_y0 + s(40.0));
        self.rounded_rect(rec_x0, rec_y0, rec_x1, rec_y1, s(8.0), RECESS_BG, 0.94);
        self.rounded_outline(rec_x0, rec_y0, rec_x1, rec_y1, s(8.0), one, WHITE, 0.11);

        let inner_pad = s(12.0);
        let spec_count = specs.len().max(1);
        let spec_step = ((rec_y1 - rec_y0 - s(8.0)) / spec_count as f32).clamp(s(20.0), s(34.0));
        let k_font = (BODY_FACE, px(12.0), 400);
        let v_font = (BODY_FACE, px(12.5), 600);
        let mut sy = rec_y0 + s(4.0) + spec_step * 0.5;
        for (idx, (k_lbl, v_txt, v_col, act)) in specs.iter().enumerate() {
            if sy + s(7.0) > rec_y1 {
                break;
            }
            let row_y0 = (sy - spec_step * 0.5).max(rec_y0 + one);
            let row_y1 = (sy + spec_step * 0.5).min(rec_y1 - one);
            if idx > 0 {
                let div_y = sy - spec_step * 0.5;
                self.fill(rec_x0 + inner_pad, div_y, rec_x1 - inner_pad, div_y + one, WHITE, 0.06);
            }
            let hov = !modal_open && act.is_some() && ui.hover_action == *act;
            if hov {
                self.rounded_rect(rec_x0 + s(4.0), row_y0, rec_x1 - s(4.0), row_y1, s(4.5), PINK, 0.14);
            }
            let kw = self.width(k_lbl, k_font);
            self.text(rec_x0 + inner_pad, sy, k_lbl, k_font, if hov { PINK_LIGHT } else { DIM });
            let v_room = ((rec_x1 - rec_x0) - inner_pad * 2.0 - kw - s(12.0)).max(s(70.0));
            let fit_v = self.fitted(v_txt, v_font, v_room);
            self.text_right(rec_x1 - inner_pad, sy, &fit_v, v_font, *v_col);
            if !modal_open
                && let Some(act) = *act
            {
                hits.push(HitRect {
                    x0: rec_x0 + s(4.0),
                    y0: row_y0,
                    x1: rec_x1 - s(4.0),
                    y1: row_y1,
                    action: act,
                    row_idx: None,
                });
            }
            sy += spec_step;
        }
            } // end Tab::Advanced | Tab::Credits
        } // end match ui.tab

        // ================================================== 5. Bottom Launch Bar (`PLAY`)
        self.fill(rail_w, foot_y0, fw, fh, FOOT_BG, 0.99);
        self.fill(rail_w, foot_y0, fw, foot_y0 + one, BORDER_SUBTLE, 1.0);

        let fmid = (foot_y0 + fh) * 0.5;
        let launch_w = s(172.0);
        let launch_x1 = fw - ws_pad;
        let launch_x0 = launch_x1 - launch_w;
        let btn_y0 = foot_y0 + s(9.0);
        let btn_y1 = fh - s(9.0);

        let dot_col = if ui.running_pid.is_some() {
            PINK
        } else if ui.status_is_error {
            WARN_RED
        } else {
            MINT
        };
        let st_left = rail_w + ws_pad;
        self.circle(st_left + s(4.0), fmid, s(3.6), dot_col, 0.98);
        let status_room = (launch_x0 - st_left - s(26.0)).max(s(120.0));
        let status_fit = self.fitted(&ui.status_text, (BODY_FACE, px(12.5), 400), status_room);
        self.text(st_left + s(15.0), fmid, &status_fit, (BODY_FACE, px(12.5), 400), BODY_TEXT);

        #[cfg(test)]
        let can_launch = ui.running_pid.is_none()
            && ((cfg.larp_exe_valid() && cfg.game_dir_valid()) || ui.preview_launch_ready);
        #[cfg(not(test))]
        let can_launch = ui.running_pid.is_none() && cfg.larp_exe_valid() && cfg.game_dir_valid();
        let launch_hov = !modal_open && can_launch && ui.hover_action == Some(Action::Launch);
        let cta_font = (HEAD_FACE, px(18.0), 700);
        let cta_r = card_r;
        if ui.running_pid.is_some() {
            self.rounded_rect(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, TAB_ACTIVE, 0.98);
            self.rounded_outline(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, one, PINK, 0.72);
            self.text_center((launch_x0 + launch_x1) * 0.5, fmid, "RUNNING…", cta_font, WHITE);
        } else if !can_launch {
            self.rounded_rect(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, PILL_BG, 0.96);
            self.rounded_outline(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, one, AMBER, 0.65);
            self.text_center((launch_x0 + launch_x1) * 0.5, fmid, "SET GAME FOLDER", (HEAD_FACE, px(14.5), 700), AMBER);
        } else {
            let (gl, gr) = if launch_hov { (PINK_HOVER, PEACH) } else { (PINK, (0xCC, 0x2B, 0x7A)) };
            self.rounded_rect_grad_y(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, gl, gr, 1.0);
            self.rounded_outline(launch_x0, btn_y0, launch_x1, btn_y1, cta_r, one, PEACH_HI, if launch_hov { 0.92 } else { 0.62 });
            let p_tw = self.width("PLAY", cta_font);
            let tri_x = (launch_x0 + launch_x1) * 0.5 - p_tw * 0.5 - s(11.0);
            self.draw_nav_icon(Tab::Play, tri_x, fmid, s(11.5), WHITE);
            self.text(tri_x + s(11.0), fmid, "PLAY", cta_font, WHITE);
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
        } else if let Some(pending) = ui.pending_shader_warning {
            hits.clear();
            self.paint_shader_warning_modal(pending, ui, k, &mut hits);
        } else if let Some(ref guide) = ui.setup_guide {
            hits.clear();
            self.paint_setup_guide_modal(guide, cfg, hw, ui, k, &mut hits);
        } else if ui.shader_cache_modal_open {
            hits.clear();
            self.paint_shader_cache_modal(hw, ui, k, &mut hits);
        }

        hits
    }

    /// Clean, spacious Play home view matching the approved `HURRICANE | VICE` design:
    /// Hero header card -> `Series S / Series X / Custom` (+ Potato..Ultra) -> 2x2 Quick Controls.
    #[allow(clippy::too_many_arguments)]
    fn paint_play_tab(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);
        let micro_font = (BODY_FACE, px(10.5), 700);
        let hero_title_font = (BODY_FACE, px(18.5), 700);
        let body_font = (BODY_FACE, px(12.0), 400);
        let bold_font = (BODY_FACE, px(12.5), 700);
        let btn_font = (BODY_FACE, px(11.5), 700);

        let mut cy = y0;

        // 1. Unified Hero Header Card (`Ready to Play` + Active Profile summary)
        let setup_banner: Option<(RowId, String)> = {
            let mut fixes: Vec<(RowId, String)> = Vec::new();
            if ui.setup_report.pagefile_level(hw) == crate::setup::CheckLevel::Fix {
                fixes.push((
                    RowId::SetupPagefile,
                    format!("Windows Virtual Memory is capped at {} GB — click for 1-click fix", hw.commit_gb),
                ));
            }
            if ui.setup_report.vendor_runtime_level(hw, ui.heap_status) == crate::setup::CheckLevel::Fix {
                let msg = match (hw.vendor, ui.heap_status) {
                    (crate::hw::GpuVendor::Nvidia, HeapStatus::Low(mb)) => {
                        format!("NVIDIA Shader Heap is too low ({mb} MiB) — click for 1-click fix")
                    }
                    _ => "Missing GPU/upscaler files — click for how to fix".to_owned(),
                };
                fixes.push((RowId::SetupVendorRuntime, msg));
            }
            if ui.setup_report.shaders_level() == crate::setup::CheckLevel::Fix {
                fixes.push((
                    RowId::SetupShaders,
                    "Shader files are missing — click for how to fix".to_owned(),
                ));
            }
            if ui.setup_report.memory_disk_level(hw) == crate::setup::CheckLevel::Fix
                && !fixes.iter().any(|(id, _)| *id == RowId::SetupVendorRuntime)
            {
                fixes.push((
                    RowId::SetupMemoryDisk,
                    "Missing core runtime files — click for how to fix".to_owned(),
                ));
            }
            if fixes.is_empty() {
                None
            } else {
                let extra = fixes.len() - 1;
                let (id, mut text) = fixes.remove(0);
                if extra > 0 {
                    text.push_str(&format!(" (+{extra} more)"));
                }
                text.push_str(" →");
                Some((id, text))
            }
        };
        let hero_h = if setup_banner.is_some() { s(106.0) } else { s(88.0) };
        let hy1 = cy + hero_h;
        self.rounded_rect_grad_h(x0, cy, x1, hy1, card_r, (0x29, 0x13, 0x33), CARD_TOP, 0.98);
        self.rounded_outline(x0, cy, x1, hy1, card_r, one, BORDER_SUBTLE, 1.0);

        let pad = s(18.0);
        let ver_short = short_version_tag(BUILD_TAG);
        let eyebrow = format!("HURRICANE | VICE  ·  {}", ver_short.to_ascii_uppercase());
        self.text(x0 + pad, cy + s(20.0), &eyebrow, micro_font, PINK_HOVER);
        self.text(x0 + pad, cy + s(42.0), "Ready to Play", hero_title_font, WHITE);

        let profile_lbl = match cfg.graphics_mode {
            GraphicsMode::SeriesS => "Series S".to_owned(),
            GraphicsMode::SeriesX => "Series X".to_owned(),
            GraphicsMode::Custom => format!("Custom ({})", match cfg.graphics_preset {
                GraphicsPreset::Potato => "Potato",
                GraphicsPreset::Low => "Low",
                GraphicsPreset::Medium => "Medium",
                GraphicsPreset::High => "High",
                GraphicsPreset::Ultra => "Ultra",
                GraphicsPreset::Custom => "PC",
            }),
        };
        let res_disp = cfg.resolution.replace('x', "×");
        let active_prof = format!("{profile_lbl}  ·  {res_disp}");
        let active_mods = cfg.mods.iter().filter(|m| m.enabled).count();
        let mods_saves = format!("{} saves  ·  {} mod{} active", cfg.save_file_count, active_mods, if active_mods == 1 { "" } else { "s" });

        if !cfg.game_dir_valid() {
            let bw = s(142.0);
            let bh = s(30.0);
            let bx1 = x1 - pad;
            let bx0 = bx1 - bw;
            let by0 = cy + (hero_h - bh) * 0.5;
            let hov = !blocked && ui.hover_action == Some(Action::BrowseGameDir);
            self.rounded_rect(bx0, by0, bx1, by0 + bh, tag_r, if hov { AMBER } else { AMBER_BG }, 0.98);
            self.rounded_outline(bx0, by0, bx1, by0 + bh, tag_r, one, AMBER, 0.90);
            self.text_center((bx0 + bx1) * 0.5, by0 + bh * 0.5, "Set Game Folder", btn_font, if hov { SELECT_INK } else { AMBER });
            if !blocked {
                hits.push(HitRect { x0: bx0, y0: by0, x1: bx1, y1: by0 + bh, action: Action::BrowseGameDir, row_idx: None });
            }
        } else {
            self.text_right(x1 - pad, cy + s(23.0), "ACTIVE PROFILE", micro_font, DIM);
            self.text_right(x1 - pad, cy + s(43.0), &active_prof, (BODY_FACE, px(13.5), 700), WHITE);
            self.text_right(x1 - pad, cy + s(64.0), &mods_saves, body_font, LILAC);
        }

        let right_reserve = s(225.0);
        let sub_txt = "Pick your graphics profile below and launch. Press F10 in-game for live settings · F9 for FPS.";
        let sub_fit = self.fitted(sub_txt, body_font, (x1 - x0 - pad * 2.0 - right_reserve).max(s(140.0)));
        self.text(x0 + pad, cy + s(66.0), &sub_fit, body_font, LILAC);

        if let Some((banner_row, ref msg)) = setup_banner {
            let wy0 = hy1 - s(28.0);
            let wy1 = hy1 - s(7.0);
            let wx0 = x0 + pad;
            let wx1 = x1 - pad;
            let act = Action::JumpToSetupRow(banner_row);
            let hov = !blocked && ui.hover_action == Some(act);
            self.rounded_rect(wx0, wy0, wx1, wy1, tag_r, if hov { (0x3A, 0x22, 0x24) } else { AMBER_BG }, 0.98);
            self.rounded_outline(wx0, wy0, wx1, wy1, tag_r, one, AMBER, if hov { 0.95 } else { 0.65 });
            let mfit = self.fitted(msg, (BODY_FACE, px(11.0), 600), (wx1 - wx0 - s(18.0)).max(s(80.0)));
            self.text(wx0 + s(9.0), (wy0 + wy1) * 0.5, &mfit, (BODY_FACE, px(11.0), 600), AMBER);
            if !blocked {
                hits.push(HitRect {
                    x0: wx0,
                    y0: wy0,
                    x1: wx1,
                    y1: wy1,
                    action: act,
                    row_idx: None,
                });
            }
        }
        cy = hy1 + s(18.0);

        // 2. Section 1: GRAPHICS PROFILE + `Display & Upscaling →` link
        self.text(x0, cy + s(6.0), "GRAPHICS PROFILE", micro_font, LILAC);
        let link_txt = "Display & Upscaling →";
        let link_font = (BODY_FACE, px(11.5), 600);
        let lw = self.width(link_txt, link_font);
        let lhov = !blocked && ui.hover_action == Some(Action::SelectTab(Tab::Graphics));
        self.text_right(x1, cy + s(6.0), link_txt, link_font, if lhov { WHITE } else { PINK_HOVER });
        if !blocked {
            hits.push(HitRect {
                x0: x1 - lw - s(8.0),
                y0: cy - s(4.0),
                x1,
                y1: cy + s(18.0),
                action: Action::SelectTab(Tab::Graphics),
                row_idx: None,
            });
        }
        cy += s(20.0);

        cy = self.paint_graphics_mode_strip(x0, cy, x1, cfg, ui, k, blocked, hits) + s(20.0);

        // 3. Section 2: QUICK CONTROLS (clean 3×2 card grid)
        if cy + s(80.0) > y1 {
            return;
        }
        self.text(x0, cy + s(6.0), "QUICK CONTROLS", micro_font, LILAC);
        cy += s(18.0);

        let gap = s(8.0);
        let cw = (x1 - x0 - gap) * 0.5;
        let ch = ((y1 - cy - gap * 2.0) / 3.0).clamp(s(44.0), s(58.0));
        let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;

        let fg_val = if cfg.frame_generation == "off" {
            "OFF".to_owned()
        } else if is_nvidia {
            format!("{} ON", cfg.frame_generation.to_ascii_uppercase())
        } else {
            "2× ON".to_owned()
        };
        let fg_sub = if is_nvidia { "DLSS Frame Gen smoothness boost" } else { "AMD FSR Frame Gen smoothness boost" };
        let fps_val = if cfg.frame_rate.is_empty()
            || cfg.frame_rate == "0"
            || cfg.frame_rate.eq_ignore_ascii_case("default")
            || cfg.frame_rate.eq_ignore_ascii_case("unlimited")
        {
            "UNLIMITED".to_owned()
        } else {
            format!("{} FPS", cfg.frame_rate)
        };
        let tk_ok = ui.setup_report.truekeys_bundled_ok || ui.setup_report.truekeys_external_ok;
        let perf_val = match cfg.perf_overlay.as_str() {
            "mini" => "MINI HUD",
            "1" => "FULL CARD",
            _ => "OFF",
        };

        let cards: [(&str, &str, String, bool, bool, Action); 6] = [
            (
                "Frame Generation",
                fg_sub,
                fg_val,
                cfg.frame_generation != "off",
                false,
                Action::CycleSetting(RowId::FrameGeneration, 1),
            ),
            (
                "FPS Limit",
                "1.0× simulation speed past 60 FPS",
                fps_val,
                false,
                false,
                Action::OpenPicker(RowId::FrameRate, 0),
            ),
            (
                "PC Controls (TrueKeys)",
                if tk_ok { "Auto-hides mouse on controller" } else { "TrueKeys files missing — click to restore" },
                if tk_ok { "ACTIVE".to_owned() } else { "RESTORE".to_owned() },
                false,
                tk_ok,
                if tk_ok { Action::SelectTab(Tab::Setup) } else { Action::RestoreTrueKeys },
            ),
            (
                "Mods",
                "Drag & drop .zip / .asi installer & manager",
                "Open →".to_owned(),
                true,
                false,
                Action::SelectTab(Tab::Mods),
            ),
            (
                "Streaming / Recording",
                if cfg.capture_mode { "Composed capture · Discord & OBS safe" } else { "Off · lowest latency (Independent Flip)" },
                if cfg.capture_mode { "ON".to_owned() } else { "OFF".to_owned() },
                cfg.capture_mode,
                false,
                Action::CycleSetting(RowId::CaptureMode, 1),
            ),
            (
                "FPS Counter (F9)",
                "Press F9 anytime in-game to toggle",
                perf_val.to_owned(),
                cfg.perf_overlay != "0",
                false,
                Action::CycleSetting(RowId::PerfOverlay, 1),
            ),
        ];

        for (i, (title, sub, val, rose_hi, mint_badge, act)) in cards.into_iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let cx0 = x0 + col as f32 * (cw + gap);
            let cy0 = cy + row as f32 * (ch + gap);
            let cx1 = cx0 + cw;
            let cy1 = cy0 + ch;
            if cy1 > y1 + 2.0 {
                continue;
            }
            let cmid = (cy0 + cy1) * 0.5;
            let hov = !blocked && ui.hover_action == Some(act);
            self.rounded_rect(cx0, cy0, cx1, cy1, card_r, if hov { ELEV_BG } else { CARD_TOP }, 0.98);
            self.rounded_outline(cx0, cy0, cx1, cy1, card_r, one, if hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);

            let cpad = s(14.0);
            if i == 3 {
                // Mod Browser link card
                let rw = self.width(&val, btn_font);
                self.text_right(cx1 - cpad, cmid, &val, btn_font, if hov { WHITE } else { PINK_HOVER });
                let troom = (cw - cpad * 2.0 - rw - s(14.0)).max(s(80.0));
                let tfit = self.fitted(title, bold_font, troom);
                let sfit = self.fitted(sub, (BODY_FACE, px(11.5), 400), troom);
                self.text(cx0 + cpad, cmid - s(8.5), &tfit, bold_font, WHITE);
                self.text(cx0 + cpad, cmid + s(9.5), &sfit, (BODY_FACE, px(11.5), 400), LILAC);
            } else {
                let pw = (self.width(&val, btn_font) + s(20.0)).max(s(66.0));
                let ph = s(25.0);
                let px1 = cx1 - cpad;
                let px0 = px1 - pw;
                let py0 = cmid - ph * 0.5;
                if mint_badge {
                    self.rounded_rect(px0, py0, px1, py0 + ph, tag_r, MINT_BG, 0.98);
                    self.rounded_outline(px0, py0, px1, py0 + ph, tag_r, one, (0x21, 0x5E, 0x48), 1.0);
                    self.text_center((px0 + px1) * 0.5, cmid, &val, btn_font, MINT);
                } else if i == 2 && !tk_ok {
                    self.rounded_rect(px0, py0, px1, py0 + ph, tag_r, if hov { AMBER } else { AMBER_BG }, 0.98);
                    self.rounded_outline(px0, py0, px1, py0 + ph, tag_r, one, AMBER, 0.90);
                    self.text_center((px0 + px1) * 0.5, cmid, &val, btn_font, if hov { SELECT_INK } else { AMBER });
                } else {
                    self.rounded_rect(px0, py0, px1, py0 + ph, tag_r, if hov { TAB_ACTIVE } else { RECESS_BG }, 0.98);
                    self.rounded_outline(
                        px0,
                        py0,
                        px1,
                        py0 + ph,
                        tag_r,
                        one,
                        if rose_hi { (0x6A, 0x35, 0x69) } else if hov { BORDER_HOVER } else { BORDER_SUBTLE },
                        1.0,
                    );
                    self.text_center((px0 + px1) * 0.5, cmid, &val, btn_font, if rose_hi { PEACH } else { WHITE });
                }
                let troom = (px0 - cx0 - cpad - s(12.0)).max(s(80.0));
                let tfit = self.fitted(title, bold_font, troom);
                let sfit = self.fitted(sub, (BODY_FACE, px(11.5), 400), troom);
                self.text(cx0 + cpad, cmid - s(8.5), &tfit, bold_font, WHITE);
                self.text(cx0 + cpad, cmid + s(9.5), &sfit, (BODY_FACE, px(11.5), 400), LILAC);
            }

            if !blocked {
                hits.push(HitRect { x0: cx0, y0: cy0, x1: cx1, y1: cy1, action: act, row_idx: None });
            }
        }
    }

    /// Clean Graphics view matching the approved `HURRICANE | VICE` design:
    /// Page header -> `Series S / Series X / Custom` (+ Potato..Ultra) -> 2 side-by-side cards
    /// (`Display` & `Upscaling & Smoothness`) with crisp clickable value buttons.
    #[allow(clippy::too_many_arguments)]
    fn paint_graphics_tab(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);
        let h_font = (BODY_FACE, px(16.5), 700);
        let sub_font = (BODY_FACE, px(11.5), 400);
        let micro_font = (BODY_FACE, px(10.5), 700);
        let lbl_font = (BODY_FACE, px(12.0), 400);
        let val_font = (BODY_FACE, px(11.5), 600);

        let mut cy = y0;

        // 1. Page Header + Active Profile Pill
        let hdr_h = s(42.0);
        self.text(x0, cy + s(11.0), "Graphics", h_font, WHITE);
        let gsub = "Choose Series S, Series X, or Custom (Potato → Ultra). Live tweaks also available in-game via F10.";
        let active_tag = match cfg.graphics_mode {
            GraphicsMode::SeriesS => "SERIES S".to_owned(),
            GraphicsMode::SeriesX => "SERIES X".to_owned(),
            GraphicsMode::Custom => format!("CUSTOM · {}", match cfg.graphics_preset {
                GraphicsPreset::Potato => "POTATO",
                GraphicsPreset::Low => "LOW",
                GraphicsPreset::Medium => "MEDIUM",
                GraphicsPreset::High => "HIGH",
                GraphicsPreset::Ultra => "ULTRA",
                GraphicsPreset::Custom => "PC",
            }),
        };
        let p_w = self.width(&active_tag, micro_font) + s(18.0);
        let p_h = s(22.0);
        let px1 = x1;
        let px0 = px1 - p_w;
        let py0 = cy + s(6.0);
        self.rounded_rect(px0, py0, px1, py0 + p_h, tag_r, PILL_BG, 0.98);
        self.rounded_outline(px0, py0, px1, py0 + p_h, tag_r, one, PINK, 0.95);
        self.text_center((px0 + px1) * 0.5, py0 + p_h * 0.5, &active_tag, micro_font, PEACH);

        let gsub_fit = self.fitted(gsub, sub_font, (px0 - x0 - s(16.0)).max(s(120.0)));
        self.text(x0, cy + s(30.0), &gsub_fit, sub_font, LILAC);
        self.fill(x0, cy + hdr_h, x1, cy + hdr_h + one, BORDER_SUBTLE, 1.0);
        cy += hdr_h + s(14.0);

        // 2. Series S / Series X / Custom (+ Potato..Ultra)
        cy = self.paint_graphics_mode_strip(x0, cy, x1, cfg, ui, k, blocked, hits) + s(16.0);

        // 3. Two clean side-by-side cards (`DISPLAY` & `UPSCALING & SMOOTHNESS`)
        let gap = s(12.0);
        let cw = (x1 - x0 - gap) * 0.5;
        let ch = (y1 - cy).clamp(s(164.0), s(232.0));
        let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;

        let res_txt = cfg.resolution.replace('x', " × ");
        let win_txt = match cfg.display_mode.as_str() {
            "windowed" => "Windowed",
            "fullscreen" => "Fullscreen",
            _ => "Borderless Fullscreen",
        };
        let fps_txt = if cfg.frame_rate.is_empty()
            || cfg.frame_rate == "0"
            || cfg.frame_rate.eq_ignore_ascii_case("default")
            || cfg.frame_rate.eq_ignore_ascii_case("unlimited")
        {
            "UNLIMITED".to_owned()
        } else {
            format!("{} FPS", cfg.frame_rate)
        };
        let up_txt = match cfg.upscaler.as_str() {
            "dlss" if is_nvidia => format!("NVIDIA DLSS · {}", title_case(&cfg.upscaler_mode)),
            "fsr" | "dlss" => format!("AMD FSR · {}", title_case(&cfg.upscaler_mode)),
            _ => "Off (Native 1:1)".to_owned(),
        };
        let fg_txt = if cfg.frame_generation == "off" {
            "OFF".to_owned()
        } else if is_nvidia {
            format!("{} ON", cfg.frame_generation.to_ascii_uppercase())
        } else {
            "2× ON".to_owned()
        };

        let left_rows: [(&str, String, bool, Action); 4] = [
            ("Resolution", res_txt, false, Action::OpenPicker(RowId::Resolution, 0)),
            ("Window Mode", win_txt.to_owned(), false, Action::OpenPicker(RowId::DisplayMode, 0)),
            ("FPS Limit", fps_txt, true, Action::OpenPicker(RowId::FrameRate, 0)),
            ("HDR10", if cfg.hdr { "On".to_owned() } else { "Off".to_owned() }, cfg.hdr, Action::CycleSetting(RowId::Hdr, 1)),
        ];
        let right_rows: [(&str, String, bool, Action); 4] = [
            ("Upscaler", up_txt, false, Action::OpenPicker(RowId::Upscaler, 0)),
            ("Upscaler Quality", title_case(&cfg.upscaler_mode), false, Action::OpenPicker(RowId::UpscalerMode, 0)),
            ("Frame Generation", fg_txt, cfg.frame_generation != "off", Action::OpenPicker(RowId::FrameGeneration, 0)),
            ("Depth of Field", if cfg.depth_of_field { "On".to_owned() } else { "Off".to_owned() }, false, Action::CycleSetting(RowId::DepthOfField, 1)),
        ];

        for (col, (card_title, rows)) in [("DISPLAY", left_rows), ("UPSCALING & SMOOTHNESS", right_rows)].into_iter().enumerate() {
            let cx0 = x0 + col as f32 * (cw + gap);
            let cx1 = cx0 + cw;
            let cy1 = cy + ch;
            self.rounded_rect(cx0, cy, cx1, cy1, card_r, CARD_TOP, 0.98);
            self.rounded_outline(cx0, cy, cx1, cy1, card_r, one, BORDER_SUBTLE, 1.0);

            let cpad = s(15.0);
            self.text(cx0 + cpad, cy + s(19.0), card_title, micro_font, LILAC);
            self.fill(cx0 + cpad, cy + s(32.0), cx1 - cpad, cy + s(32.0) + one, BORDER_SUBTLE, 1.0);

            let body_y0 = cy + s(38.0);
            let row_h = ((cy1 - body_y0 - s(8.0)) / 4.0).max(s(28.0));
            for (r, (lbl, val, accent, act)) in rows.into_iter().enumerate() {
                let ry0 = body_y0 + r as f32 * row_h;
                let rmid = ry0 + row_h * 0.5;
                let hov = !blocked && ui.hover_action == Some(act);
                let bw = (self.width(&val, val_font) + s(20.0)).min(cw * 0.58).max(s(58.0));
                let bh = (row_h - s(8.0)).clamp(s(22.0), s(28.0));
                let bx1 = cx1 - cpad;
                let bx0 = bx1 - bw;
                let by0 = rmid - bh * 0.5;
                self.rounded_rect(bx0, by0, bx1, by0 + bh, tag_r, if hov { ELEV_BG } else { RECESS_BG }, 0.98);
                self.rounded_outline(
                    bx0,
                    by0,
                    bx1,
                    by0 + bh,
                    tag_r,
                    one,
                    if hov { PINK } else if accent { (0x6A, 0x35, 0x69) } else { BORDER_SUBTLE },
                    1.0,
                );
                let vfit = self.fitted(&val, val_font, (bw - s(10.0)).max(s(30.0)));
                self.text_center((bx0 + bx1) * 0.5, rmid, &vfit, val_font, if accent { PEACH } else { WHITE });
                let lfit = self.fitted(lbl, lbl_font, (bx0 - cx0 - cpad - s(10.0)).max(s(60.0)));
                self.text(cx0 + cpad, rmid, &lfit, lbl_font, if hov { WHITE } else { BODY_TEXT });
                if !blocked {
                    hits.push(HitRect { x0: cx0 + s(6.0), y0: ry0, x1: cx1 - s(6.0), y1: ry0 + row_h, action: act, row_idx: None });
                }
            }
        }
    }

    /// Clean Updates & Saves view matching the approved `HURRICANE | VICE` design.
    #[allow(clippy::too_many_arguments)]
    fn paint_credits_tab(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);
        let accent_h = s(2.2).max(2.0);
        let short_ver = short_version_tag(BUILD_TAG);

        let h_font = (BODY_FACE, px(16.5), 700);
        let sub_font = (BODY_FACE, px(11.5), 400);
        let title_font = (BODY_FACE, px(14.0), 700);
        let card_title_font = (BODY_FACE, px(12.2), 700);
        let meta_font = (BODY_FACE, px(11.3), 600);
        let body_font = (BODY_FACE, px(11.0), 400);
        let names_font = (BODY_FACE, px(10.5), 400);
        let pill_font = (HEAD_FACE, px(10.5), 700);
        let btn_font = (BODY_FACE, px(11.2), 700);
        let foot_font = (BODY_FACE, px(10.2), 400);

        let mut cy = y0;
        let hdr_h = s(42.0);

        // Right-aligned quick links (keeps Action::OpenSupport hit count >= 2 with sidebar).
        let mut rx = x1;
        let bh = s(28.0);
        let by0 = cy + s(6.0);
        let bmid = by0 + bh * 0.5;
        for (lbl, act, primary) in [
            ("LarpCity", Action::OpenUpstreamGitHub, false),
            ("GitHub", Action::OpenHurricaneGitHub, false),
            ("Fluxer Support", Action::OpenSupport, true),
        ] {
            let bw = self.width(lbl, btn_font) + s(20.0);
            let bx0 = rx - bw;
            let hov = !blocked && ui.hover_action == Some(act);
            if primary {
                let (gt, gb) = if hov { (PINK_HOVER, PINK) } else { ((0xF4, 0x55, 0xA2), (0xCC, 0x2B, 0x7A)) };
                self.rounded_rect_grad_y(bx0, by0, rx, by0 + bh, tag_r, gt, gb, 1.0);
                self.rounded_outline(bx0, by0, rx, by0 + bh, tag_r, one, PEACH_HI, 0.72);
                self.text_center((bx0 + rx) * 0.5, bmid, lbl, btn_font, WHITE);
            } else {
                self.rounded_rect(bx0, by0, rx, by0 + bh, tag_r, if hov { ELEV_BG } else { RECESS_BG }, 0.98);
                self.rounded_outline(bx0, by0, rx, by0 + bh, tag_r, one, if hov { PINK } else { BORDER_HOVER }, 1.0);
                self.text_center((bx0 + rx) * 0.5, bmid, lbl, btn_font, if hov { WHITE } else { BODY_TEXT });
            }
            if !blocked {
                hits.push(HitRect { x0: bx0, y0: by0, x1: rx, y1: by0 + bh, action: act, row_idx: None });
            }
            rx = bx0 - s(6.0);
        }

        let hdr_room = (rx - x0 - s(10.0)).max(s(140.0));
        self.text(x0, cy + s(11.0), "Credits & Community", h_font, WHITE);
        let sub_fit = self.fitted(
            "Flower in a Hurricane — free, open-source, and built alongside the community.",
            sub_font,
            hdr_room,
        );
        self.text(x0, cy + s(30.0), &sub_fit, sub_font, LILAC);
        self.fill(x0, cy + hdr_h, x1, cy + hdr_h + one, BORDER_SUBTLE, 1.0);
        cy += hdr_h + s(12.0);

        // Hero card: Hurricane | Vice & Khameli0n
        let ws_w = (x1 - x0).max(s(300.0));
        let hero_h = s(102.0);
        self.rounded_rect_grad_y(x0, cy, x1, cy + hero_h, card_r, CARD_TOP, CARD_BOT, 0.98);
        self.rounded_outline(x0, cy, x1, cy + hero_h, card_r, one, BORDER_SUBTLE, 1.0);
        self.fill_top_accent_clipped(x0, cy, x1, cy + hero_h, card_r, accent_h, PINK, PEACH, 0.95);

        self.draw_swirl_icon(x0 + s(30.0), cy + hero_h * 0.5, s(15.0));
        let hx = x0 + s(58.0);
        let badge_txt = "FREE · NO DONATIONS · GPL-3.0";
        let badge_w = self.width(badge_txt, pill_font) + s(16.0);
        let badge_h = s(20.0);
        let badge_x1 = x1 - s(16.0);
        let badge_x0 = badge_x1 - badge_w;
        let badge_y0 = cy + s(13.0);
        self.rounded_rect(badge_x0, badge_y0, badge_x1, badge_y0 + badge_h, tag_r, MINT_BG, 0.98);
        self.rounded_outline(badge_x0, badge_y0, badge_x1, badge_y0 + badge_h, tag_r, one, MINT, 0.45);
        self.text_center((badge_x0 + badge_x1) * 0.5, badge_y0 + badge_h * 0.5, badge_txt, pill_font, MINT_HI);

        let hero_title = format!("Hurricane  |  Vice  ·  {short_ver}");
        let ht_fit = self.fitted(&hero_title, title_font, (badge_x0 - hx - s(12.0)).max(s(120.0)));
        self.text(hx, cy + s(21.0), &ht_fit, title_font, WHITE);

        let hero_meta = format!("Maintained by Khameli0n  ·  Co-engineered with Google Gemini (v1 → {short_ver})");
        let hm_fit = self.fitted(&hero_meta, meta_font, (x1 - hx - s(16.0)).max(s(120.0)));
        self.text(hx, cy + s(40.0), &hm_fit, meta_font, PEACH_HI);

        let hero_body = "Built to keep the PC version simple, smooth, and reliable right out of the box — guided by real play.log telemetry, hardware profiling, and fresh PGO. Hurricane never accepts donations, subscriptions, or payments: modding belongs to the community and stays free.";
        let hero_lines = self.wrap(hero_body, body_font, (x1 - hx - s(18.0)).max(s(160.0)));
        let mut ly = cy + s(60.0);
        for line in hero_lines.iter().take(2) {
            self.text(hx, ly, line, body_font, BODY_TEXT);
            ly += s(16.0);
        }
        cy += hero_h + s(10.0);

        // Helper closure-style macro to paint a clean contributor card without overflow.
        let mut draw_group = |cx0: f32, cy0: f32, cx1: f32, cy1: f32, title: &str, tag: &str, body: &str| {
            self.rounded_rect(cx0, cy0, cx1, cy1, card_r, CARD_TOP, 0.98);
            self.rounded_outline(cx0, cy0, cx1, cy1, card_r, one, BORDER_SUBTLE, 1.0);
            let pad = s(13.0);
            let tw = self.width(tag, pill_font) + s(12.0);
            let th = s(17.0);
            let tx1 = cx1 - pad;
            let tx0 = tx1 - tw;
            let ty0 = cy0 + s(10.0);
            self.rounded_rect(tx0, ty0, tx1, ty0 + th, tag_r, PILL_BG, 0.95);
            self.rounded_outline(tx0, ty0, tx1, ty0 + th, tag_r, one, BORDER_SUBTLE, 0.9);
            self.text_center((tx0 + tx1) * 0.5, ty0 + th * 0.5, tag, pill_font, LILAC);

            let tfit = self.fitted(title, card_title_font, (tx0 - cx0 - pad - s(8.0)).max(s(60.0)));
            self.text(cx0 + pad, cy0 + s(18.5), &tfit, card_title_font, WHITE);
            self.fill(cx0 + pad, cy0 + s(32.0), cx1 - pad, cy0 + s(32.0) + one, BORDER_SUBTLE, 0.7);

            let line_h = s(14.5);
            let start_y = cy0 + s(46.0);
            let max_y = cy1 - s(8.0);
            let lines = self.wrap(body, names_font, (cx1 - cx0 - pad * 2.0).max(s(80.0)));
            let mut yy = start_y;
            for line in lines {
                if yy + s(5.0) > max_y {
                    break;
                }
                self.text(cx0 + pad, yy, &line, names_font, BODY_TEXT);
                yy += line_h;
            }
        };

        let gutter = s(10.0);
        let foot_reserve = s(22.0);
        let rem_h = (y1 - cy - foot_reserve).max(s(220.0));
        let r1_h = (rem_h * 0.52).floor();
        let r2_h = (rem_h - r1_h - gutter).max(s(100.0));

        // Top row (2 cards): Upstream Foundations (44%) | Core Engine & Shaders (56%)
        let c1_w = ((ws_w - gutter) * 0.44).floor();
        draw_group(
            x0,
            cy,
            x0 + c1_w,
            cy + r1_h,
            "Upstream Foundations",
            "PIONEERS",
            "Standing on the shoulders of the people who made this possible: LarpCity (larpcity/larp), CNF (original runtime), Marvisak (VIctory), Darner (TrustNo1), FiveNine (TrueKeys), VODKA (skuza-oss), vodka-rdna (VGLALALA), Legend (fixafail), funk-larp (funkyraptorzz), and XCL (ivall, GPL-2.0 reference).",
        );
        draw_group(
            x0 + c1_w + gutter,
            cy,
            x1,
            cy + r1_h,
            "Core Engine, Shaders & Stability",
            "32 CONTRIBUTORS",
            "@vanya890, @ZerefDragnee1l, @Kal0s-design, @weidana678-star, @snakeed, @erdtreefaithful, @yyc160, @kadiratesdev, @ambrosia-works, @Lakanya, @smacket-dev, @prikhi, @SteamEngineAmur, @ExzoTikStyle, @unluckiestly, @mikakod, @az1111mb, @HolyRoses, @DriifterSelf, @Logan1h, @iws322112, @rtho782, @kirksw, @talfour, @Sans0001010, @owsware, @Bud-Open, @SousaTrashBin, @s3lverd, @startRED, @byburak3525, and Mitto.",
        );

        // Bottom row (3 equal cards): AMD & Forks | Controls & UI | Moderators & Testers
        let r2_y0 = cy + r1_h + gutter;
        let col3_w = ((ws_w - gutter * 2.0) / 3.0).floor();
        draw_group(
            x0,
            r2_y0,
            x0 + col3_w,
            r2_y0 + r2_h,
            "AMD, Forks & Linux",
            "16",
            "@Naessah, @Dyll-Dot, @Skilletz-ttv, @Spo7ty, @iceboerg00 (larp-amd), @Bov3rs (larp-amd), @Zelbrad (VIda-LARP), @skuza-oss (VODKA), @VGLALALA (vodka-rdna), @fixafail, @funkyraptorzz, @hasmangreg, @StormicK, @MrStuffnStuff, @cadae, and @r32601366.",
        );
        draw_group(
            x0 + col3_w + gutter,
            r2_y0,
            x0 + col3_w * 2.0 + gutter,
            r2_y0 + r2_h,
            "Controls, UI & Launchers",
            "14",
            "@isaac-btw (Americas Launcher), @Stygia, @greedtv92, @IndianStalker, @Kassadd, @860776819, @Logard0, @Lynat1k, @Wraithstalker90, @H-Bole, @Magn-coder, @SheppardX, @Omnicrash, and @compl3xity1337.",
        );
        draw_group(
            x0 + (col3_w + gutter) * 2.0,
            r2_y0,
            x1,
            r2_y0 + r2_h,
            "Moderators & Testers",
            "THANK YOU",
            "Massive thanks to Xinsys, NotPecunia, and every AMD & NVIDIA playtester whose real-world logs, shader captures, and honest feedback kept crashes, audio glitches, VRAM limits, and pacing issues in check.",
        );

        let foot_fit = self.fitted(
            "Zero game files, keys, or copyrighted artwork  ·  Licensed under GPL-3.0-or-later  ·  github.com/Kham-Dev/Hurricane",
            foot_font,
            ws_w,
        );
        self.text(x0, y1 - s(8.0), &foot_fit, foot_font, DIM);
    }

    fn paint_updates_tab(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);
        let h_font = (BODY_FACE, px(16.5), 700);
        let bold_font = (BODY_FACE, px(13.0), 700);
        let sub_font = (BODY_FACE, px(11.5), 400);
        let btn_font = (BODY_FACE, px(11.5), 700);

        let mut cy = y0;
        let hdr_h = s(42.0);
        self.text(x0, cy + s(11.0), "Updates & Saves", h_font, WHITE);
        let sub_fit = self.fitted(
            "1-click GitHub updates or drag a Hurricane .zip onto the window. Saves, mods & cache are never wiped.",
            sub_font,
            (x1 - x0).max(s(140.0)),
        );
        self.text(x0, cy + s(30.0), &sub_fit, sub_font, LILAC);
        self.fill(x0, cy + hdr_h, x1, cy + hdr_h + one, BORDER_SUBTLE, 1.0);
        cy += hdr_h + s(14.0);

        // Card 1: Current Version + Check / Install Update
        let c1_h = s(68.0);
        self.rounded_rect(x0, cy, x1, cy + c1_h, card_r, CARD_TOP, 0.98);
        self.rounded_outline(x0, cy, x1, cy + c1_h, card_r, one, BORDER_SUBTLE, 1.0);
        let c1_mid = cy + c1_h * 0.5;
        let (u_title, u_sub, u_btn, u_act, u_mint) = match &ui.update_state {
            crate::updater::UpdateState::Available(rel) => (
                format!("Update Ready: {}", rel.tag),
                "Saves, mods, shader cache & settings stay untouched.".to_owned(),
                "Update Now",
                Action::InstallUpdate,
                true,
            ),
            crate::updater::UpdateState::Checking => (
                format!("Hurricane | Vice {} Installed", short_version_tag(BUILD_TAG)),
                "Checking Kham-Dev/Hurricane releases on GitHub...".to_owned(),
                "Checking...",
                Action::CheckUpdates,
                false,
            ),
            crate::updater::UpdateState::Downloading(msg) => (
                "Installing Hurricane Update...".to_owned(),
                msg.clone(),
                "Installing...",
                Action::CheckUpdates,
                false,
            ),
            _ => (
                format!("Hurricane | Vice {} Installed", short_version_tag(BUILD_TAG)),
                "Checks Kham-Dev/Hurricane releases cleanly.".to_owned(),
                "Check for Updates",
                Action::CheckUpdates,
                false,
            ),
        };
        let bw = self.width(u_btn, btn_font) + s(28.0);
        let bh = s(30.0);
        let bx1 = x1 - s(16.0);
        let bx0 = bx1 - bw;
        let by0 = c1_mid - bh * 0.5;
        let uhov = !blocked && ui.hover_action == Some(u_act);
        if u_mint {
            self.rounded_rect(bx0, by0, bx1, by0 + bh, tag_r, if uhov { MINT_HI } else { MINT }, 0.98);
            self.text_center((bx0 + bx1) * 0.5, c1_mid, u_btn, btn_font, SELECT_INK);
        } else {
            let (gt, gb) = if uhov { (PINK_HOVER, PINK) } else { ((0xF4, 0x55, 0xA2), (0xCC, 0x2B, 0x7A)) };
            self.rounded_rect_grad_y(bx0, by0, bx1, by0 + bh, tag_r, gt, gb, 1.0);
            self.rounded_outline(bx0, by0, bx1, by0 + bh, tag_r, one, PEACH_HI, 0.72);
            self.text_center((bx0 + bx1) * 0.5, c1_mid, u_btn, btn_font, WHITE);
        }
        if !blocked {
            hits.push(HitRect { x0: bx0, y0: by0, x1: bx1, y1: by0 + bh, action: u_act, row_idx: None });
        }
        let troom = (bx0 - x0 - s(28.0)).max(s(120.0));
        let ut_fit = self.fitted(&u_title, bold_font, troom);
        let us_fit = self.fitted(&u_sub, sub_font, troom);
        self.text(x0 + s(16.0), c1_mid - s(9.0), &ut_fit, bold_font, WHITE);
        self.text(x0 + s(16.0), c1_mid + s(10.0), &us_fit, sub_font, LILAC);
        cy += c1_h + s(12.0);

        // Card 2: Drag & Drop a Hurricane Update .ZIP Here (clickable too!)
        let c2_h = s(80.0);
        let dhov = !blocked && ui.hover_action == Some(Action::ImportBuildFile);
        self.rounded_rect(x0, cy, x1, cy + c2_h, card_r, if dhov { ELEV_BG } else { CARD_TOP }, 0.96);
        self.rounded_outline(x0, cy, x1, cy + c2_h, card_r, one, if dhov { PINK } else { (0x5B, 0x35, 0x7A) }, 1.0);
        let c2_mid = cy + c2_h * 0.5;
        self.text_center((x0 + x1) * 0.5, c2_mid - s(9.0), "Drag & Drop a Hurricane Update .ZIP Here", bold_font, PEACH_HI);
        self.text_center(
            (x0 + x1) * 0.5,
            c2_mid + s(10.0),
            "Auto-detects whether you dropped a Hurricane update or a game mod — or click to browse.",
            sub_font,
            LILAC,
        );
        if !blocked {
            hits.push(HitRect { x0, y0: cy, x1, y1: cy + c2_h, action: Action::ImportBuildFile, row_idx: None });
        }
        cy += c2_h + s(12.0);

        // Card 3: Save Backups
        let c3_h = s(72.0);
        if cy + c3_h <= y1 {
            self.rounded_rect(x0, cy, x1, cy + c3_h, card_r, CARD_TOP, 0.98);
            self.rounded_outline(x0, cy, x1, cy + c3_h, card_r, one, BORDER_SUBTLE, 1.0);
            let mid = cy + c3_h * 0.5;
            let mut rx = x1 - s(14.0);
            for (lbl, act) in [
                ("Export .ZIP", Action::ExportSavesZip),
                ("Snatch Saves", Action::SnatchSavesAuto),
                ("Restore", Action::RestoreSaveBackup),
                ("Backup Saves", Action::BackupSavesNow),
            ] {
                let w = self.width(lbl, btn_font) + s(20.0);
                let h = s(27.0);
                let x_start = rx - w;
                let y_start = mid - h * 0.5;
                let hov = !blocked && ui.hover_action == Some(act);
                self.rounded_rect(x_start, y_start, rx, y_start + h, tag_r, if hov { ELEV_BG } else { RECESS_BG }, 0.98);
                self.rounded_outline(x_start, y_start, rx, y_start + h, tag_r, one, if hov { PINK } else { BORDER_HOVER }, 1.0);
                self.text_center((x_start + rx) * 0.5, mid, lbl, btn_font, if hov { WHITE } else { BODY_TEXT });
                if !blocked {
                    hits.push(HitRect { x0: x_start, y0: y_start, x1: rx, y1: y_start + h, action: act, row_idx: None });
                }
                rx = x_start - s(6.0);
            }
            let stitle = format!("Save Backups ({} saves protected)", cfg.save_file_count);
            let sroom = (rx - x0 - s(24.0)).max(s(100.0));
            let st_fit = self.fitted(&stitle, bold_font, sroom);
            let ss_fit = self.fitted("Saved inside Larp\\backups\\ — never overwritten by updates.", sub_font, sroom);
            self.text(x0 + s(16.0), mid - s(9.0), &st_fit, bold_font, WHITE);
            self.text(x0 + s(16.0), mid + s(10.0), &ss_fit, sub_font, LILAC);
            cy += c3_h + s(12.0);
        }

        // Card 4: Archived Builds & Maintenance
        let c4_h = s(72.0);
        if cy + c4_h <= y1 {
            self.rounded_rect(x0, cy, x1, cy + c4_h, card_r, CARD_TOP, 0.98);
            self.rounded_outline(x0, cy, x1, cy + c4_h, card_r, one, BORDER_SUBTLE, 1.0);
            let mid = cy + c4_h * 0.5;
            let mut rx = x1 - s(14.0);
            for (lbl, act) in [
                ("Reset Graphics", Action::ResetConsoleDefaults),
                ("Reset Shader Cache", Action::OpenShaderCacheModal),
                ("Switch Build", Action::OpenPicker(RowId::SelectArchivedBuild, 0)),
            ] {
                let w = self.width(lbl, btn_font) + s(20.0);
                let h = s(27.0);
                let x_start = rx - w;
                let y_start = mid - h * 0.5;
                let hov = !blocked && ui.hover_action == Some(act);
                self.rounded_rect(x_start, y_start, rx, y_start + h, tag_r, if hov { ELEV_BG } else { RECESS_BG }, 0.98);
                self.rounded_outline(x_start, y_start, rx, y_start + h, tag_r, one, if hov { PINK } else { BORDER_HOVER }, 1.0);
                self.text_center((x_start + rx) * 0.5, mid, lbl, btn_font, if hov { WHITE } else { BODY_TEXT });
                if !blocked {
                    hits.push(HitRect { x0: x_start, y0: y_start, x1: rx, y1: y_start + h, action: act, row_idx: None });
                }
                rx = x_start - s(6.0);
            }
            let btitle = format!("Builds & Shader Cache ({} archived · {} MB cache)", cfg.archived_builds.len(), cfg.cache_pipelines_mb);
            let broom = (rx - x0 - s(24.0)).max(s(100.0));
            let bt_fit = self.fitted(&btitle, bold_font, broom);
            let bs_fit = self.fitted("Roll back to any archived engine build or clear compiled pipeline cache.", sub_font, broom);
            self.text(x0 + s(16.0), mid - s(9.0), &bt_fit, bold_font, WHITE);
            self.text(x0 + s(16.0), mid + s(10.0), &bs_fit, sub_font, LILAC);
        }
    }

    /// Clean PC Setup health cards view matching the approved `HURRICANE | VICE` design.
    #[allow(clippy::too_many_arguments)]
    fn paint_setup_tab(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);
        let h_font = (BODY_FACE, px(16.5), 700);
        let bold_font = (BODY_FACE, px(12.5), 700);
        let sub_font = (BODY_FACE, px(11.5), 400);
        let btn_font = (BODY_FACE, px(11.0), 700);

        let mut cy = y0;
        let hdr_h = s(42.0);
        self.text(x0, cy + s(11.0), "PC Setup", h_font, WHITE);
        let mut hdr_rx = x1;
        let r_h = s(26.0);
        let ry0 = cy + s(5.0);
        for (lbl, act) in [
            ("Rescan", Action::RescanPcSetup),
            ("Reset Shader Cache", Action::OpenShaderCacheModal),
        ] {
            let bw = self.width(lbl, btn_font) + s(20.0);
            let bx0 = hdr_rx - bw;
            let hov = !blocked && ui.hover_action == Some(act);
            self.rounded_rect(bx0, ry0, hdr_rx, ry0 + r_h, tag_r, if hov { ELEV_BG } else { CARD_TOP }, 0.98);
            self.rounded_outline(bx0, ry0, hdr_rx, ry0 + r_h, tag_r, one, if hov { PINK } else { BORDER_HOVER }, 1.0);
            self.text_center((bx0 + hdr_rx) * 0.5, ry0 + r_h * 0.5, lbl, btn_font, WHITE);
            if !blocked {
                hits.push(HitRect { x0: bx0, y0: ry0, x1: hdr_rx, y1: ry0 + r_h, action: act, row_idx: None });
            }
            hdr_rx = bx0 - s(8.0);
        }
        let sfit = self.fitted(
            "Click any row for a plain-English explanation and step-by-step fix.",
            sub_font,
            (hdr_rx - x0 - s(8.0)).max(s(120.0)),
        );
        self.text(x0, cy + s(30.0), &sfit, sub_font, LILAC);
        self.fill(x0, cy + hdr_h, x1, cy + hdr_h + one, BORDER_SUBTLE, 1.0);
        cy += hdr_h + s(12.0);

        let mut rows = rows_for_tab_full(Tab::Setup, cfg, hw, &ui.update_state, ui.heap_status, &ui.setup_report);
        // Surface actionable Fix / Warn health checks at the very top so users never miss a 1-click Fix.
        rows.sort_by_key(|r| match &r.kind {
            RowKind::HealthCheck { status: crate::setup::CheckLevel::Fix, .. } => 0u8,
            RowKind::HealthCheck { status: crate::setup::CheckLevel::Warn, .. } => 1u8,
            _ => 2u8,
        });
        let avail_h = (y1 - cy).max(s(120.0));
        let gap = s(5.0);
        let n_fit = rows.len().clamp(1, 10) as f32;
        let item_h = ((avail_h - gap * (n_fit - 1.0)) / n_fit).clamp(s(40.0), s(48.0));
        let vis = (((avail_h + gap) / (item_h + gap)).floor() as usize).max(1);
        let max_scroll = rows.len().saturating_sub(vis);
        self.list_visible_rows = vis;
        self.list_max_scroll = max_scroll;
        let scroll = ui.list_scroll.min(max_scroll);

        for row in rows.iter().skip(scroll).take(vis) {
            if cy + item_h > y1 + 2.0 {
                break;
            }
            let rmid = cy + item_h * 0.5;
            let guide_act = Action::OpenSetupGuide(row.id);
            let row_hov = !blocked && ui.hover_action == Some(guide_act);
            self.rounded_rect(x0, cy, x1, cy + item_h, card_r, if row_hov { ELEV_BG } else { CARD_TOP }, 0.98);
            self.rounded_outline(
                x0,
                cy,
                x1,
                cy + item_h,
                card_r,
                one,
                if row_hov { BORDER_HOVER } else { BORDER_SUBTLE },
                1.0,
            );

            let mut right_limit = x1 - s(14.0);
            if let RowKind::HealthCheck { status, value, action, .. } = &row.kind {
                if let Some((btn_lbl, act)) = action {
                    let bw = (self.width(btn_lbl, btn_font) + s(20.0)).max(s(66.0));
                    let bh = s(25.0);
                    let bx0 = right_limit - bw;
                    let by0 = rmid - bh * 0.5;
                    let hov = !blocked && ui.hover_action == Some(*act);
                    let is_fix = matches!(status, crate::setup::CheckLevel::Fix);
                    if is_fix {
                        self.rounded_rect(bx0, by0, right_limit, by0 + bh, tag_r, if hov { PINK_HOVER } else { PINK }, 0.98);
                        self.text_center((bx0 + right_limit) * 0.5, rmid, btn_lbl, btn_font, WHITE);
                    } else {
                        self.rounded_rect(bx0, by0, right_limit, by0 + bh, tag_r, if hov { AMBER } else { AMBER_BG }, 0.98);
                        self.rounded_outline(bx0, by0, right_limit, by0 + bh, tag_r, one, AMBER, 0.85);
                        self.text_center((bx0 + right_limit) * 0.5, rmid, btn_lbl, btn_font, if hov { SELECT_INK } else { AMBER });
                    }
                    // Push action button hit BEFORE the row-wide guide hit (first hit wins).
                    if !blocked {
                        hits.push(HitRect { x0: bx0, y0: by0, x1: right_limit, y1: by0 + bh, action: *act, row_idx: None });
                    }
                    right_limit = bx0 - s(6.0);

                    // Subtle `?` guide button beside any 1-click button so users can read steps first.
                    let qw = s(24.0);
                    let qx0 = right_limit - qw;
                    self.rounded_rect(qx0, by0, right_limit, by0 + bh, tag_r, if row_hov { PILL_BG } else { RECESS_BG }, 0.98);
                    self.rounded_outline(qx0, by0, right_limit, by0 + bh, tag_r, one, if row_hov { PINK } else { BORDER_SUBTLE }, 1.0);
                    self.text_center((qx0 + right_limit) * 0.5, rmid, "?", btn_font, if row_hov { WHITE } else { LILAC });
                    right_limit = qx0 - s(10.0);
                } else {
                    let (pill_lbl, bg, rim, fg, bh) = match status {
                        crate::setup::CheckLevel::Ok => ("OK", MINT_BG, (0x21, 0x5E, 0x48), MINT, s(22.0)),
                        crate::setup::CheckLevel::Warn => (
                            "See Why ▸",
                            if row_hov { AMBER } else { AMBER_BG },
                            AMBER,
                            if row_hov { SELECT_INK } else { AMBER },
                            s(24.0),
                        ),
                        crate::setup::CheckLevel::Fix => (
                            "How to Fix ▸",
                            if row_hov { PINK_HOVER } else { PINK },
                            PEACH_HI,
                            WHITE,
                            s(25.0),
                        ),
                        crate::setup::CheckLevel::Checking => ("Checking…", PILL_BG, BORDER_HOVER, LILAC, s(22.0)),
                    };
                    let bw = (self.width(pill_lbl, btn_font) + s(18.0)).max(s(44.0));
                    let bx0 = right_limit - bw;
                    let by0 = rmid - bh * 0.5;
                    self.rounded_rect(bx0, by0, right_limit, by0 + bh, tag_r, bg, 0.98);
                    self.rounded_outline(bx0, by0, right_limit, by0 + bh, tag_r, one, rim, 0.95);
                    self.text_center((bx0 + right_limit) * 0.5, rmid, pill_lbl, btn_font, fg);
                    right_limit = bx0 - s(10.0);
                }
                if !blocked {
                    hits.push(HitRect { x0, y0: cy, x1, y1: cy + item_h, action: guide_act, row_idx: None });
                }
                let troom = (right_limit - x0 - s(24.0)).max(s(100.0));
                let l_fit = self.fitted(&row.label, bold_font, troom);
                let v_fit = self.fitted(value, sub_font, troom);
                self.text(x0 + s(14.0), rmid - s(8.5), &l_fit, bold_font, WHITE);
                self.text(x0 + s(14.0), rmid + s(9.5), &v_fit, sub_font, LILAC);
            }
            cy += item_h + gap;
        }
    }

    /// Unified `Series S` / `Series X` / `Custom` 3-card selector on Play & Graphics tabs.
    /// Selecting `Custom` expands the 5-step `Potato · Low · Medium · High · Ultra` strip.
    #[allow(clippy::too_many_arguments)]
    fn paint_graphics_mode_strip(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        cfg: &LauncherConfig,
        ui: &UiState,
        k: f32,
        modal_open: bool,
        hits: &mut Vec<HitRect>,
    ) -> f32 {
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);
        let gap = s(12.0);
        let w = (x1 - x0 - gap * 2.0) / 3.0;
        let card_h = s(78.0);
        let y1 = y0 + card_h;

        let title_font = (BODY_FACE, px(13.0), 700);
        let tag_font = (BODY_FACE, px(10.5), 700);
        let sub_font = (BODY_FACE, px(11.5), 400);

        for (i, mode) in GraphicsMode::ALL.into_iter().enumerate() {
            let cx0 = x0 + i as f32 * (w + gap);
            let cx1 = cx0 + w;
            let active = cfg.graphics_mode == mode;
            let hov = !modal_open && ui.hover_action == Some(Action::SetGraphicsMode(mode));

            if active {
                self.rounded_rect_grad_y(cx0, y0, cx1, y1, card_r, ROW_SEL_L, ELEV_BG, 0.98);
                self.rounded_outline(cx0, y0, cx1, y1, card_r, one, PINK, 0.98);
            } else {
                self.rounded_rect(cx0, y0, cx1, y1, card_r, if hov { ELEV_BG } else { CARD_TOP }, 0.98);
                self.rounded_outline(cx0, y0, cx1, y1, card_r, one, if hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);
            }

            let pad = s(13.0);
            let top_mid = y0 + s(21.0);
            self.text(cx0 + pad, top_mid, mode.title(), title_font, WHITE);

            let tag_txt = mode.short_tag();
            let tw = self.width(tag_txt, tag_font) + s(14.0);
            let tx1 = cx1 - pad;
            let tx0 = tx1 - tw;
            let th = s(18.0);
            self.rounded_rect(tx0, top_mid - th * 0.5, tx1, top_mid + th * 0.5, tag_r, if active { PINK } else { RAIL_BG }, 0.98);
            if !active {
                self.rounded_outline(tx0, top_mid - th * 0.5, tx1, top_mid + th * 0.5, tag_r, one, BORDER_SUBTLE, 1.0);
            }
            self.text_center((tx0 + tx1) * 0.5, top_mid, tag_txt, tag_font, if active { WHITE } else { LILAC });

            let lines = self.wrap(mode.description(), sub_font, (w - pad * 2.0).max(s(40.0)));
            for (li, line) in lines.iter().take(2).enumerate() {
                self.text(cx0 + pad, y0 + s(43.0) + li as f32 * s(15.5), line, sub_font, if active { BODY_TEXT } else { LILAC });
            }

            if !modal_open {
                hits.push(HitRect {
                    x0: cx0,
                    y0,
                    x1: cx1,
                    y1,
                    action: Action::SetGraphicsMode(mode),
                    row_idx: None,
                });
            }
        }

        if cfg.graphics_mode != GraphicsMode::Custom {
            return y1;
        }

        // Expandable 5-step Custom PC Quality Strip: Potato · Low · Medium · High · Ultra
        let box_y0 = y1 + s(10.0);
        let box_h = s(72.0);
        let box_y1 = box_y0 + box_h;
        self.rounded_rect(x0, box_y0, x1, box_y1, card_r, CARD_TOP, 0.98);
        self.rounded_outline(x0, box_y0, x1, box_y1, card_r, one, BORDER_SUBTLE, 1.0);

        let hdr_mid = box_y0 + s(18.0);
        let lbl_font = (BODY_FACE, px(10.5), 700);
        self.text(x0 + s(14.0), hdr_mid, "CUSTOM QUALITY PRESET", lbl_font, PINK_HOVER);
        let tier_desc = match cfg.graphics_preset {
            GraphicsPreset::Potato => "Maximum FPS — minimal shadows, reduced draw distance & 50% crowd/traffic.",
            GraphicsPreset::Low => "Light Series S budget tuning — strong FPS for 8 GB cards.",
            GraphicsPreset::Medium => "Balanced Series X baseline — crisp visuals and steady frame times.",
            GraphicsPreset::High => "Enhanced PC shadows, reflections, draw distance & 125% world density.",
            GraphicsPreset::Ultra => "Uncompromised max draw distance, RT fidelity & 150% density (16–24 GB VRAM).",
            GraphicsPreset::Custom => "Custom F10 overrides active — click any tier below to reset cleanly.",
        };
        let d_room = (x1 - x0 - s(190.0)).max(s(80.0));
        let d_fit = self.fitted(tier_desc, sub_font, d_room);
        self.text_right(x1 - s(14.0), hdr_mid, &d_fit, sub_font, LILAC);

        let btn_y0 = box_y0 + s(32.0);
        let btn_y1 = box_y1 - s(10.0);
        let bgap = s(8.0);
        let bw = (x1 - x0 - s(28.0) - bgap * 4.0) / 5.0;
        let btn_font = (BODY_FACE, px(12.0), 700);
        for (i, preset) in GraphicsPreset::SELECTABLE.into_iter().enumerate() {
            let bx0 = x0 + s(14.0) + i as f32 * (bw + bgap);
            let bx1 = bx0 + bw;
            let active = cfg.graphics_preset == preset;
            let hov = !modal_open && ui.hover_action == Some(Action::SetCustomTier(preset));
            let short = match preset {
                GraphicsPreset::Potato => "Potato",
                GraphicsPreset::Low => "Low",
                GraphicsPreset::Medium => "Medium",
                GraphicsPreset::High => "High",
                GraphicsPreset::Ultra => "Ultra",
                GraphicsPreset::Custom => "Custom",
            };
            if active {
                self.rounded_rect(bx0, btn_y0, bx1, btn_y1, tag_r, PINK, 0.98);
                self.rounded_outline(bx0, btn_y0, bx1, btn_y1, tag_r, one, PEACH_HI, 0.85);
            } else {
                self.rounded_rect(bx0, btn_y0, bx1, btn_y1, tag_r, if hov { ELEV_BG } else { RECESS_BG }, 0.96);
                self.rounded_outline(bx0, btn_y0, bx1, btn_y1, tag_r, one, if hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);
            }
            self.text_center((bx0 + bx1) * 0.5, (btn_y0 + btn_y1) * 0.5, short, btn_font, if active || hov { WHITE } else { LILAC });
            if !modal_open {
                hits.push(HitRect {
                    x0: bx0,
                    y0: btn_y0,
                    x1: bx1,
                    y1: btn_y1,
                    action: Action::SetCustomTier(preset),
                    row_idx: None,
                });
            }
        }
        box_y1
    }

    /// Clean, Vortex-style Drag & Drop Mod Detector & Installer (zero stretched thumbnails;
    /// scales cleanly at any window size or maximized).
    #[allow(clippy::too_many_arguments)]
    fn paint_mod_browser(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);
        let head_font = (BODY_FACE, px(16.5), 700);
        let btn_font = (BODY_FACE, px(11.0), 700);
        let body_font = (BODY_FACE, px(11.5), 400);
        let bold_font = (BODY_FACE, px(12.5), 700);
        let micro_font = (BODY_FACE, px(10.5), 700);

        let mut cy = y0;

        // 1. Header row: Title + Install / Open Mods / Refresh / Fix Deps
        let hdr_h = s(38.0);
        let hmid = cy + hdr_h * 0.5;
        self.text(x0, cy + s(10.0), "Mods", head_font, WHITE);

        let missing_deps = cfg.missing_mod_deps();
        let mut rx = x1;
        let bh = s(26.0);
        let by0 = hmid - bh * 0.5;
        let mut push_hdr_btn = |this: &mut Self, lbl: &str, act: Action, primary: bool, warn: bool| {
            let bw = this.width(lbl, btn_font) + s(20.0);
            let bx1 = rx;
            let bx0 = bx1 - bw;
            let hov = !blocked && ui.hover_action == Some(act);
            if primary {
                let (gt, gb) = if hov { (PINK_HOVER, PINK) } else { ((0xF4, 0x55, 0xA2), (0xCC, 0x2B, 0x7A)) };
                this.rounded_rect_grad_y(bx0, by0, bx1, by0 + bh, card_r, gt, gb, 1.0);
                this.rounded_outline(bx0, by0, bx1, by0 + bh, card_r, one, PEACH_HI, 0.72);
                this.text_center((bx0 + bx1) * 0.5, hmid, lbl, btn_font, WHITE);
            } else if warn {
                this.rounded_rect(bx0, by0, bx1, by0 + bh, card_r, if hov { AMBER } else { AMBER_BG }, 0.98);
                this.rounded_outline(bx0, by0, bx1, by0 + bh, card_r, one, AMBER, 0.85);
                this.text_center((bx0 + bx1) * 0.5, hmid, lbl, btn_font, if hov { SELECT_INK } else { AMBER });
            } else {
                this.rounded_rect(bx0, by0, bx1, by0 + bh, card_r, if hov { ELEV_BG } else { CARD_TOP }, 0.98);
                this.rounded_outline(bx0, by0, bx1, by0 + bh, card_r, one, if hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);
                this.text_center((bx0 + bx1) * 0.5, hmid, lbl, btn_font, if hov { WHITE } else { BODY_TEXT });
            }
            if !blocked {
                hits.push(HitRect { x0: bx0, y0: by0, x1: bx1, y1: by0 + bh, action: act, row_idx: None });
            }
            rx = bx0 - s(6.0);
        };
        push_hdr_btn(self, "+ Install .ZIP / .ASI", Action::InstallModFile, true, false);
        push_hdr_btn(self, "Open Mods", Action::OpenMods, false, false);
        push_hdr_btn(self, "Refresh", Action::RefreshMods, false, false);
        if !missing_deps.is_empty() {
            push_hdr_btn(self, "Fix Missing Deps", Action::FixMissingModDeps, false, true);
        }

        let sub_fit = self.fitted(
            "Drag & drop .zip / .asi / .dll mods here to install safely. Missing runtimes are detected automatically.",
            body_font,
            (rx - x0 - s(12.0)).max(s(120.0)),
        );
        self.text(x0, cy + s(29.0), &sub_fit, body_font, LILAC);
        self.fill(x0, cy + hdr_h + s(3.0), x1, cy + hdr_h + s(3.0) + one, BORDER_SUBTLE, 1.0);
        cy += hdr_h + s(12.0);

        // 2. Harmonized Amber Safety & Clean-Log Reminder Bar + `Disable All Mods`
        let warn_h = s(32.0);
        let wy1 = cy + warn_h;
        self.rounded_rect(x0, cy, x1, wy1, card_r, AMBER_BG, 0.98);
        self.rounded_outline(x0, cy, x1, wy1, card_r, one, (0x6B, 0x4A, 0x34), 1.0);
        self.fill_grad_y_clipped(x0, cy, x0 + s(3.0).max(2.0), wy1, (x0, cy, x1, wy1, card_r), AMBER, AMBER, 1.0);

        let dis_lbl = "Disable All Mods";
        let dis_w = self.width(dis_lbl, btn_font) + s(20.0);
        let dis_x1 = x1 - s(8.0);
        let dis_x0 = dis_x1 - dis_w;
        let dis_y0 = cy + s(4.0);
        let dis_y1 = wy1 - s(4.0);
        let dis_hov = !blocked && ui.hover_action == Some(Action::DisableAllMods);
        self.rounded_rect(dis_x0, dis_y0, dis_x1, dis_y1, tag_r, if dis_hov { (0x44, 0x2A, 0x24) } else { (0x2D, 0x1D, 0x21) }, 0.98);
        self.rounded_outline(dis_x0, dis_y0, dis_x1, dis_y1, tag_r, one, AMBER, if dis_hov { 0.95 } else { 0.65 });
        self.text_center((dis_x0 + dis_x1) * 0.5, (dis_y0 + dis_y1) * 0.5, dis_lbl, btn_font, AMBER);
        if !blocked {
            hits.push(HitRect { x0: dis_x0, y0: dis_y0, x1: dis_x1, y1: dis_y1, action: Action::DisableAllMods, row_idx: None });
        }

        let notice_txt = "Notice: Always virus-scan third-party mods. Fluxer Support requires a clean play.log with ALL mods disabled.";
        let notice_fit = self.fitted(notice_txt, body_font, (dis_x0 - x0 - s(20.0)).max(s(80.0)));
        self.text(x0 + s(12.0), (cy + wy1) * 0.5, &notice_fit, body_font, (0xEC, 0xD7, 0xBC));
        cy = wy1 + s(10.0);

        // 3. Drag & Drop Mod Installer Zone (clickable to pick a local .zip / .asi / .dll!)
        let drop_h = s(64.0);
        let dy1 = cy + drop_h;
        let dhov = !blocked && ui.hover_action == Some(Action::InstallModFile);
        self.rounded_rect(x0, cy, x1, dy1, card_r, if dhov { ELEV_BG } else { CARD_TOP }, 0.98);
        self.rounded_outline(x0, cy, x1, dy1, card_r, one, if dhov { PINK } else { (0x5B, 0x35, 0x7A) }, 1.0);
        let dmid = (cy + dy1) * 0.5;

        let rt_txt = format!(
            "ViceHook {}  ·  ScriptHookVI {}",
            if cfg.has_vice_hook { "✓" } else { "—" },
            if cfg.has_script_hook_vi { "✓" } else { "—" }
        );
        let rt_w = self.width(&rt_txt, btn_font) + s(20.0);
        let rt_x1 = x1 - s(14.0);
        let rt_x0 = rt_x1 - rt_w;
        let rt_h = s(24.0);
        self.rounded_rect(rt_x0, dmid - rt_h * 0.5, rt_x1, dmid + rt_h * 0.5, tag_r, RECESS_BG, 0.98);
        self.rounded_outline(rt_x0, dmid - rt_h * 0.5, rt_x1, dmid + rt_h * 0.5, tag_r, one, BORDER_SUBTLE, 1.0);
        self.text_center((rt_x0 + rt_x1) * 0.5, dmid, &rt_txt, btn_font, if cfg.has_vice_hook || cfg.has_script_hook_vi { MINT } else { LILAC });

        let droom = (rt_x0 - x0 - s(28.0)).max(s(120.0));
        let dt_fit = self.fitted("Drag & Drop Any Mod (.ZIP / .ASI / .DLL) Here — or Click to Browse", bold_font, droom);
        let ds_fit = self.fitted(
            "Unpacks safely into mods\\ · Strips proxy DLLs · Auto-checks ViceHook & ScriptHookVI PE imports",
            body_font,
            droom,
        );
        self.text(x0 + s(16.0), dmid - s(9.0), &dt_fit, bold_font, PEACH_HI);
        self.text(x0 + s(16.0), dmid + s(10.0), &ds_fit, body_font, LILAC);
        if !blocked {
            hits.push(HitRect { x0, y0: cy, x1, y1: dy1, action: Action::InstallModFile, row_idx: None });
        }
        cy = dy1 + s(10.0);

        // 4. Bottom Core Runtimes Strip (1-click ViceHook / ScriptHookVI installer)
        let rt_bar_h = s(42.0);
        let rt_bar_y0 = (y1 - rt_bar_h).max(cy + s(120.0));

        // 5. Installed Mods Detector & Manager Table (Vortex-style clean rows, zero images)
        let list_y1 = (rt_bar_y0 - s(10.0)).max(cy + s(90.0));
        self.rounded_rect(x0, cy, x1, list_y1, card_r, CARD_TOP, 0.98);
        self.rounded_outline(x0, cy, x1, list_y1, card_r, one, BORDER_SUBTLE, 1.0);

        let lhdr_h = s(32.0);
        let lhdr_mid = cy + lhdr_h * 0.5;
        let enabled_cnt = cfg.mods.iter().filter(|m| m.enabled).count();
        self.text(x0 + s(14.0), lhdr_mid, "INSTALLED MODS", micro_font, LILAC);
        let count_txt = format!("{enabled_cnt} active  ·  {} total", cfg.mods.len());
        self.text_right(x1 - s(14.0), lhdr_mid, &count_txt, micro_font, if enabled_cnt > 0 { MINT } else { DIM });
        self.fill(x0 + one, cy + lhdr_h, x1 - one, cy + lhdr_h + one, BORDER_SUBTLE, 1.0);

        let rows_y0 = cy + lhdr_h + s(6.0);
        let rows_y1 = list_y1 - s(6.0);
        let row_h = s(46.0);
        let avail_h = (rows_y1 - rows_y0).max(row_h);
        let vis = ((avail_h / row_h).floor() as usize).max(1);
        let max_scroll = cfg.mods.len().saturating_sub(vis);
        self.list_visible_rows = vis;
        self.list_max_scroll = max_scroll;
        let scroll = ui.list_scroll.min(max_scroll);

        if cfg.mods.is_empty() {
            let emid = (rows_y0 + rows_y1) * 0.5;
            self.text_center((x0 + x1) * 0.5, emid - s(8.0), "No mods detected in mods\\ yet", bold_font, BODY_TEXT);
            self.text_center(
                (x0 + x1) * 0.5,
                emid + s(10.0),
                "Drag a .zip, .asi, or .dll mod anywhere onto Hurricane to install it cleanly.",
                body_font,
                DIM,
            );
        } else {
            let mut ry = rows_y0;
            for (midx, m) in cfg.mods.iter().enumerate().skip(scroll).take(vis) {
                if ry + row_h > rows_y1 + 2.0 {
                    break;
                }
                let rmid = ry + row_h * 0.5;
                let rx0 = x0 + s(10.0);
                let rx1 = x1 - s(10.0);
                let tg_act = Action::ToggleInstalledMod(midx);
                let rm_act = Action::UninstallMod(midx);
                let tg_hov = !blocked && ui.hover_action == Some(tg_act);
                let rm_hov = !blocked && ui.hover_action == Some(rm_act);

                if tg_hov || rm_hov {
                    self.rounded_rect(rx0, ry + s(2.0), rx1, ry + row_h - s(2.0), tag_r, ELEV_BG, 0.72);
                }
                if midx + 1 < cfg.mods.len() {
                    self.fill(rx0 + s(4.0), ry + row_h - one, rx1 - s(4.0), ry + row_h, BORDER_SUBTLE, 0.65);
                }

                // Right controls: Enabled/Disabled toggle + Remove
                let btn_h = s(25.0);
                let by0 = rmid - btn_h * 0.5;
                let by1 = by0 + btn_h;
                let rm_w = s(68.0);
                let rm_x1 = rx1 - s(6.0);
                let rm_x0 = rm_x1 - rm_w;
                let tg_w = s(86.0);
                let tg_x1 = rm_x0 - s(6.0);
                let tg_x0 = tg_x1 - tg_w;

                self.rounded_rect(tg_x0, by0, tg_x1, by1, tag_r, if m.enabled { MINT_BG } else if tg_hov { TAB_ACTIVE } else { RECESS_BG }, 0.98);
                self.rounded_outline(tg_x0, by0, tg_x1, by1, tag_r, one, if m.enabled { MINT } else { BORDER_HOVER }, 0.85);
                self.text_center((tg_x0 + tg_x1) * 0.5, rmid, if m.enabled { "Enabled ✓" } else { "Disabled" }, btn_font, if m.enabled { MINT } else { BODY_TEXT });

                self.rounded_rect(rm_x0, by0, rm_x1, by1, tag_r, if rm_hov { WARN_BG } else { RECESS_BG }, 0.98);
                self.rounded_outline(rm_x0, by0, rm_x1, by1, tag_r, one, if rm_hov { WARN_RED } else { BORDER_SUBTLE }, 0.95);
                self.text_center((rm_x0 + rm_x1) * 0.5, rmid, "Remove", btn_font, if rm_hov { WARN_RED } else { LILAC });

                if !blocked {
                    hits.push(HitRect { x0: tg_x0, y0: by0, x1: tg_x1, y1: by1, action: tg_act, row_idx: None });
                    hits.push(HitRect { x0: rm_x0, y0: by0, x1: rm_x1, y1: by1, action: rm_act, row_idx: None });
                }

                // Left status dot + mod name + PE dependency check
                let dot_col = if !m.missing_deps.is_empty() { AMBER } else if m.enabled { MINT } else { DIM };
                self.circle(rx0 + s(12.0), rmid, s(3.8), dot_col, 0.98);

                let tx = rx0 + s(24.0);
                let troom = (tg_x0 - tx - s(14.0)).max(s(80.0));
                let name_fit = self.fitted(&m.name, bold_font, troom);
                self.text(tx, rmid - s(8.0), &name_fit, bold_font, if m.enabled { WHITE } else { LILAC });

                let dep_line = if !m.missing_deps.is_empty() {
                    format!("Missing runtime: {} — click Fix Missing Deps above", m.missing_deps.join(", "))
                } else if !m.required_deps.is_empty() {
                    let ver = m.version.as_deref().map(|v| format!("{v} · ")).unwrap_or_default();
                    format!("{ver}Verified PE import: {} present in mods\\", m.required_deps.join(", "))
                } else if let Some(ref v) = m.version {
                    format!("{v} · Standalone .asi in mods\\")
                } else {
                    "Standalone .asi detected in mods\\".to_owned()
                };
                let dfit = self.fitted(&dep_line, body_font, troom);
                self.text(tx, rmid + s(9.5), &dfit, body_font, if !m.missing_deps.is_empty() { AMBER } else { DIM });

                ry += row_h;
            }
        }

        // Paint Bottom Core Runtimes Strip (1-click ViceHook & ScriptHookVI install/reinstall)
        if rt_bar_y0 + rt_bar_h <= y1 + 2.0 {
            let manifest = crate::mods::load_manifest(&cfg.root_dir);
            self.rounded_rect(x0, rt_bar_y0, x1, rt_bar_y0 + rt_bar_h, card_r, CARD_TOP, 0.98);
            self.rounded_outline(x0, rt_bar_y0, x1, rt_bar_y0 + rt_bar_h, card_r, one, BORDER_SUBTLE, 1.0);
            let bmid = rt_bar_y0 + rt_bar_h * 0.5;
            let mut bx = x1 - s(10.0);
            for (cidx, cm) in ui.mod_catalog.iter().enumerate().take(2).rev() {
                let installed = crate::mods::is_catalog_mod_installed(&cfg.root_dir, cm, &manifest);
                let short_name = if cm.id == "vicehook" { "ViceHook" } else { "ScriptHookVI" };
                let lbl = if installed { format!("{short_name} ✓") } else { format!("Install {short_name}") };
                let bw = self.width(&lbl, btn_font) + s(20.0);
                let bh = s(25.0);
                let bx0 = bx - bw;
                let by0 = bmid - bh * 0.5;
                let act = Action::InstallCatalogMod(cidx);
                let hov = !blocked && ui.hover_action == Some(act);
                if installed {
                    self.rounded_rect(bx0, by0, bx, by0 + bh, tag_r, if hov { ELEV_BG } else { MINT_BG }, 0.98);
                    self.rounded_outline(bx0, by0, bx, by0 + bh, tag_r, one, (0x21, 0x5E, 0x48), 1.0);
                    self.text_center((bx0 + bx) * 0.5, bmid, &lbl, btn_font, MINT);
                } else {
                    self.rounded_rect(bx0, by0, bx, by0 + bh, tag_r, if hov { ELEV_BG } else { RECESS_BG }, 0.98);
                    self.rounded_outline(bx0, by0, bx, by0 + bh, tag_r, one, if hov { PINK } else { BORDER_HOVER }, 1.0);
                    self.text_center((bx0 + bx) * 0.5, bmid, &lbl, btn_font, if hov { WHITE } else { PEACH });
                }
                if !blocked {
                    hits.push(HitRect { x0: bx0, y0: by0, x1: bx, y1: by0 + bh, action: act, row_idx: None });
                }
                bx = bx0 - s(6.0);
            }
            let rfit = self.fitted("Core Runtimes (1-Click Install / Repair)", body_font, (bx - x0 - s(24.0)).max(s(80.0)));
            self.text(x0 + s(14.0), bmid, &rfit, body_font, LILAC);
        }
    }

    /// Required Mod Browser safety & clean-log support warning modal shown before browsing mods.
    #[allow(clippy::too_many_arguments)]
    fn paint_mod_warning_modal(
        &mut self,
        area_x0: f32,
        area_y0: f32,
        area_x1: f32,
        area_y1: f32,
        ui: &UiState,
        k: f32,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);

        // Dim only the workspace so the user can still navigate sidebar tabs freely
        self.fill(area_x0, area_y0, area_x1, area_y1, (0x08, 0x04, 0x0D), 0.86);

        let mw = s(520.0).min(area_x1 - area_x0 - s(36.0));
        let mh = s(310.0).min(area_y1 - area_y0 - s(28.0));
        let mx0 = ((area_x0 + area_x1 - mw) * 0.5).max(area_x0 + s(12.0));
        let my0 = ((area_y0 + area_y1 - mh) * 0.5).max(area_y0 + s(12.0));
        let mx1 = mx0 + mw;
        let my1 = my0 + mh;

        self.rounded_rect(mx0, my0, mx1, my1, card_r, MODAL_BG, 0.99);
        self.rounded_outline(mx0, my0, mx1, my1, card_r, one, (0x7D, 0x55, 0x3B), 1.0);
        self.fill_top_accent_clipped(mx0, my0, mx1, my1, card_r, s(2.5).max(2.0), AMBER, AMBER, 1.0);

        let pad = s(20.0);
        let badge_sz = s(30.0);
        self.rounded_rect(mx0 + pad, my0 + s(18.0), mx0 + pad + badge_sz, my0 + s(18.0) + badge_sz, tag_r, AMBER_BG, 0.98);
        self.rounded_outline(mx0 + pad, my0 + s(18.0), mx0 + pad + badge_sz, my0 + s(18.0) + badge_sz, tag_r, one, AMBER, 0.8);
        self.text_center(mx0 + pad + badge_sz * 0.5, my0 + s(18.0) + badge_sz * 0.5, "!", (HEAD_FACE, px(18.0), 700), AMBER);

        let tx = mx0 + pad + badge_sz + s(12.0);
        self.text(tx, my0 + s(25.0), "BEFORE YOU CONTINUE", (HEAD_FACE, px(11.5), 700), AMBER);
        self.text(tx, my0 + s(41.0), "Mod Safety & Support Policy", (HEAD_FACE, px(18.0), 700), WHITE);
        self.fill(mx0 + pad, my0 + s(58.0), mx1 - pad, my0 + s(58.0) + one, BORDER_SUBTLE, 1.0);

        let box_w = mw - pad * 2.0;
        let body_font = (BODY_FACE, px(11.8), 400);
        let sub_h_font = (HEAD_FACE, px(13.0), 700);

        // Box 1: Clean play.log without mods for support
        let b1_y0 = my0 + s(70.0);
        let b1_y1 = b1_y0 + s(80.0);
        self.rounded_rect(mx0 + pad, b1_y0, mx1 - pad, b1_y1, card_r, (0x1E, 0x14, 0x24), 0.98);
        self.rounded_outline(mx0 + pad, b1_y0, mx1 - pad, b1_y1, card_r, one, (0x49, 0x32, 0x44), 1.0);
        self.fill_grad_y_clipped(mx0 + pad, b1_y0, mx0 + pad + s(3.0).max(2.0), b1_y1, (mx0 + pad, b1_y0, mx1 - pad, b1_y1, card_r), AMBER, AMBER, 1.0);
        self.text(mx0 + pad + s(12.0), b1_y0 + s(16.0), "1. SUPPORT REQUIRES A CLEAN .LOG WITHOUT MODS", sub_h_font, AMBER);
        let l1 = self.wrap(
            "If you experience crashes or bugs and ask for help in Fluxer Support, disable all mods first and send a fresh play.log from an unmodded launch.",
            body_font,
            box_w - s(24.0),
        );
        for (i, line) in l1.iter().take(3).enumerate() {
            self.text(mx0 + pad + s(12.0), b1_y0 + s(35.0) + i as f32 * s(16.0), line, body_font, BODY_TEXT);
        }

        // Box 2: Caution & Virus Scan
        let b2_y0 = b1_y1 + s(10.0);
        let b2_y1 = b2_y0 + s(80.0);
        self.rounded_rect(mx0 + pad, b2_y0, mx1 - pad, b2_y1, card_r, (0x1E, 0x12, 0x24), 0.98);
        self.rounded_outline(mx0 + pad, b2_y0, mx1 - pad, b2_y1, card_r, one, (0x57, 0x2B, 0x49), 1.0);
        self.fill_grad_y_clipped(mx0 + pad, b2_y0, mx0 + pad + s(3.0).max(2.0), b2_y1, (mx0 + pad, b2_y0, mx1 - pad, b2_y1, card_r), PINK, PINK, 1.0);
        self.text(mx0 + pad + s(12.0), b2_y0 + s(16.0), "2. INSTALL WITH CAUTION & VIRUS-SCAN EVERY MOD", sub_h_font, PEACH);
        let l2 = self.wrap(
            "Community mods are built by third-party authors outside Hurricane. Always install at your own risk and run a virus scan (Windows Defender / VirusTotal) before installing.",
            body_font,
            box_w - s(24.0),
        );
        for (i, line) in l2.iter().take(3).enumerate() {
            self.text(mx0 + pad + s(12.0), b2_y0 + s(35.0) + i as f32 * s(16.0), line, body_font, BODY_TEXT);
        }

        // Footer buttons: Back to Play + I Understand — Open Mod Browser
        let btn_h = s(32.0);
        let by1 = my1 - s(16.0);
        let by0 = by1 - btn_h;
        let btn_font = (BODY_FACE, px(12.0), 700);
        let ok_lbl = "I Understand — Open Mods";
        let ok_w = self.width(ok_lbl, btn_font) + s(26.0);
        let ok_x1 = mx1 - pad;
        let ok_x0 = ok_x1 - ok_w;
        let bk_lbl = "Back to Play";
        let bk_w = self.width(bk_lbl, btn_font) + s(24.0);
        let bk_x1 = ok_x0 - s(8.0);
        let bk_x0 = bk_x1 - bk_w;

        let ok_hov = ui.hover_action == Some(Action::AcceptModWarning);
        let bk_hov = ui.hover_action == Some(Action::DeclineModWarning);
        self.rounded_rect(bk_x0, by0, bk_x1, by1, card_r, if bk_hov { ELEV_BG } else { CARD_TOP }, 0.98);
        self.rounded_outline(bk_x0, by0, bk_x1, by1, card_r, one, if bk_hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);
        self.text_center((bk_x0 + bk_x1) * 0.5, (by0 + by1) * 0.5, bk_lbl, btn_font, BODY_TEXT);

        self.rounded_rect(ok_x0, by0, ok_x1, by1, card_r, if ok_hov { PINK_HOVER } else { PINK }, 0.99);
        self.rounded_outline(ok_x0, by0, ok_x1, by1, card_r, one, PEACH_HI, 0.85);
        self.text_center((ok_x0 + ok_x1) * 0.5, (by0 + by1) * 0.5, ok_lbl, btn_font, WHITE);

        hits.push(HitRect { x0: bk_x0, y0: by0, x1: bk_x1, y1: by1, action: Action::DeclineModWarning, row_idx: None });
        hits.push(HitRect { x0: ok_x0, y0: by0, x1: ok_x1, y1: by1, action: Action::AcceptModWarning, row_idx: None });
    }

    /// Confirmation modal shown before applying a graphics preset/mode or Depth of Field change
    /// that can trigger a fresh shader compilation on the next launch.
    fn paint_shader_warning_modal(
        &mut self,
        pending: PendingShaderChange,
        ui: &UiState,
        k: f32,
        hits: &mut Vec<HitRect>,
    ) {
        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);

        self.fill(0.0, 0.0, fw, fh, (0x08, 0x04, 0x0D), 0.80);

        let mw = s(470.0).min(fw - s(48.0));
        let mh = s(212.0).min(fh - s(48.0));
        let mx0 = ((fw - mw) * 0.5).max(s(16.0));
        let my0 = ((fh - mh) * 0.5).max(s(16.0));
        let mx1 = mx0 + mw;
        let my1 = my0 + mh;

        self.rounded_rect(mx0, my0, mx1, my1, card_r, MODAL_BG, 0.99);
        self.rounded_outline(mx0, my0, mx1, my1, card_r, one, (0x7D, 0x55, 0x3B), 1.0);
        self.fill_top_accent_clipped(mx0, my0, mx1, my1, card_r, s(2.5).max(2.0), AMBER, AMBER, 1.0);

        let pad = s(20.0);
        let badge_sz = s(30.0);
        self.rounded_rect(mx0 + pad, my0 + s(18.0), mx0 + pad + badge_sz, my0 + s(18.0) + badge_sz, tag_r, AMBER_BG, 0.98);
        self.rounded_outline(mx0 + pad, my0 + s(18.0), mx0 + pad + badge_sz, my0 + s(18.0) + badge_sz, tag_r, one, AMBER, 0.8);
        self.text_center(mx0 + pad + badge_sz * 0.5, my0 + s(18.0) + badge_sz * 0.5, "!", (HEAD_FACE, px(18.0), 700), AMBER);

        let tx = mx0 + pad + badge_sz + s(12.0);
        self.text(tx, my0 + s(25.0), "BEFORE YOU SWITCH", (HEAD_FACE, px(11.5), 700), AMBER);
        self.text(tx, my0 + s(41.0), "Fresh Shader Load Required", (HEAD_FACE, px(17.5), 700), WHITE);
        self.fill(mx0 + pad, my0 + s(58.0), mx1 - pad, my0 + s(58.0) + one, BORDER_SUBTLE, 1.0);

        let change_desc = match pending {
            PendingShaderChange::GraphicsMode(mode) => format!("Switch graphics mode to {}?", mode.title()),
            PendingShaderChange::CustomTier(preset) => format!("Switch graphics preset to {}?", preset.label()),
            PendingShaderChange::ToggleDepthOfField { target_on } => {
                format!("Turn Depth of Field {}?", if target_on { "On" } else { "Off" })
            }
        };
        let box_w = mw - pad * 2.0;
        let body_font = (BODY_FACE, px(12.0), 400);
        self.text(mx0 + pad, my0 + s(80.0), &change_desc, (BODY_FACE, px(12.8), 700), WHITE);
        let msg = "Changing this setting can trigger a fresh shader load on your next launch (this can take a few minutes). Nothing has been changed yet.";
        for (i, line) in self.wrap(msg, body_font, box_w).iter().take(3).enumerate() {
            self.text(mx0 + pad, my0 + s(103.0) + i as f32 * s(17.0), line, body_font, BODY_TEXT);
        }

        let btn_h = s(32.0);
        let by1 = my1 - s(16.0);
        let by0 = by1 - btn_h;
        let btn_font = (BODY_FACE, px(12.0), 700);
        let ok_lbl = "Apply Change";
        let ok_w = self.width(ok_lbl, btn_font) + s(26.0);
        let ok_x1 = mx1 - pad;
        let ok_x0 = ok_x1 - ok_w;
        let ca_lbl = "Cancel";
        let ca_w = self.width(ca_lbl, btn_font) + s(26.0);
        let ca_x1 = ok_x0 - s(8.0);
        let ca_x0 = ca_x1 - ca_w;

        let ok_hov = ui.hover_action == Some(Action::ConfirmShaderWarning);
        let ca_hov = ui.hover_action == Some(Action::CancelShaderWarning);
        self.rounded_rect(ca_x0, by0, ca_x1, by1, card_r, if ca_hov { ELEV_BG } else { CARD_TOP }, 0.98);
        self.rounded_outline(ca_x0, by0, ca_x1, by1, card_r, one, if ca_hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);
        self.text_center((ca_x0 + ca_x1) * 0.5, (by0 + by1) * 0.5, ca_lbl, btn_font, BODY_TEXT);

        self.rounded_rect(ok_x0, by0, ok_x1, by1, card_r, if ok_hov { PINK_HOVER } else { PINK }, 0.99);
        self.rounded_outline(ok_x0, by0, ok_x1, by1, card_r, one, PEACH_HI, 0.85);
        self.text_center((ok_x0 + ok_x1) * 0.5, (by0 + by1) * 0.5, ok_lbl, btn_font, WHITE);

        hits.push(HitRect { x0: ca_x0, y0: by0, x1: ca_x1, y1: by1, action: Action::CancelShaderWarning, row_idx: None });
        hits.push(HitRect { x0: ok_x0, y0: by0, x1: ok_x1, y1: by1, action: Action::ConfirmShaderWarning, row_idx: None });
    }

    /// Plain-English step-by-step tutorial modal shown when clicking any `PC Setup` row,
    /// the top-bar NVIDIA heap pill, a Play-tab warning banner, or when an automatic fix fails.
    #[allow(clippy::too_many_arguments)]
    fn paint_setup_guide_modal(
        &mut self,
        guide: &SetupGuideState,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        hits: &mut Vec<HitRect>,
    ) {
        let info = build_setup_guide(guide.row_id, cfg, hw, ui.heap_status, &ui.setup_report);
        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);

        self.fill(0.0, 0.0, fw, fh, (0x08, 0x04, 0x0D), 0.82);

        let mw = s(560.0).min(fw - s(40.0));
        let pad = s(20.0);
        let box_w = mw - pad * 2.0;
        let body_font = (BODY_FACE, px(12.0), 400);
        let step_font = (BODY_FACE, px(11.8), 400);
        let bold_font = (BODY_FACE, px(11.8), 700);

        let err_lines: Vec<String> = guide
            .error_note
            .as_deref()
            .map(|e| self.wrap(e, body_font, box_w - s(24.0)))
            .unwrap_or_default();
        let sum_lines = self.wrap(&info.summary, body_font, box_w);
        let wrapped_steps: Vec<Vec<String>> = info
            .steps
            .iter()
            .map(|st| self.wrap(st, step_font, box_w - s(46.0)))
            .collect();

        let err_h = if err_lines.is_empty() { 0.0 } else { s(22.0) + err_lines.len().min(3) as f32 * s(16.5) + s(10.0) };
        let sum_h = sum_lines.len().min(4) as f32 * s(16.5) + s(14.0);
        let steps_inner_h: f32 = wrapped_steps
            .iter()
            .map(|ls| (ls.len().min(4) as f32 * s(16.5)).max(s(20.0)) + s(8.0))
            .sum();
        let steps_box_h = s(36.0) + steps_inner_h + s(12.0);
        let mh = (s(72.0) + err_h + sum_h + steps_box_h + s(66.0)).min(fh - s(28.0));

        let mx0 = ((fw - mw) * 0.5).max(s(14.0));
        let my0 = ((fh - mh) * 0.5).max(s(14.0));
        let mx1 = mx0 + mw;
        let my1 = my0 + mh;

        let (accent, accent_bg, rim, icon, eyebrow) = match info.level {
            crate::setup::CheckLevel::Fix => (PINK, WARN_BG, (0x7D, 0x36, 0x56), "!", "ACTION NEEDED"),
            crate::setup::CheckLevel::Warn => (AMBER, AMBER_BG, (0x7D, 0x55, 0x3B), "!", "RECOMMENDED"),
            crate::setup::CheckLevel::Ok => (MINT, MINT_BG, (0x21, 0x5E, 0x48), "✓", "ALL GOOD"),
            crate::setup::CheckLevel::Checking => (LILAC, PILL_BG, BORDER_HOVER, "…", "CHECKING"),
        };

        self.rounded_rect(mx0, my0, mx1, my1, card_r, MODAL_BG, 0.99);
        self.rounded_outline(mx0, my0, mx1, my1, card_r, one, rim, 1.0);
        self.fill_top_accent_clipped(mx0, my0, mx1, my1, card_r, s(2.5).max(2.0), accent, accent, 1.0);

        let badge_sz = s(30.0);
        self.rounded_rect(mx0 + pad, my0 + s(18.0), mx0 + pad + badge_sz, my0 + s(18.0) + badge_sz, tag_r, accent_bg, 0.98);
        self.rounded_outline(mx0 + pad, my0 + s(18.0), mx0 + pad + badge_sz, my0 + s(18.0) + badge_sz, tag_r, one, accent, 0.85);
        self.text_center(mx0 + pad + badge_sz * 0.5, my0 + s(18.0) + badge_sz * 0.5, icon, (HEAD_FACE, px(17.0), 700), accent);

        let tx = mx0 + pad + badge_sz + s(12.0);
        self.text(tx, my0 + s(25.0), eyebrow, (HEAD_FACE, px(11.5), 700), accent);
        let t_fit = self.fitted(&info.title, (HEAD_FACE, px(17.5), 700), (mx1 - pad - tx).max(s(100.0)));
        self.text(tx, my0 + s(41.0), &t_fit, (HEAD_FACE, px(17.5), 700), WHITE);
        self.fill(mx0 + pad, my0 + s(58.0), mx1 - pad, my0 + s(58.0) + one, BORDER_SUBTLE, 1.0);

        let mut cy = my0 + s(70.0);
        let btn_h = s(32.0);
        let by1 = my1 - s(16.0);
        let by0 = by1 - btn_h;

        if !err_lines.is_empty() {
            let eh = s(18.0) + err_lines.len().min(3) as f32 * s(16.0);
            self.rounded_rect(mx0 + pad, cy, mx1 - pad, cy + eh, card_r, WARN_BG, 0.98);
            self.rounded_outline(mx0 + pad, cy, mx1 - pad, cy + eh, card_r, one, PINK, 0.85);
            for (i, line) in err_lines.iter().take(3).enumerate() {
                self.text(mx0 + pad + s(12.0), cy + s(16.0) + i as f32 * s(16.0), line, body_font, PEACH);
            }
            cy += eh + s(10.0);
        }

        for (i, line) in sum_lines.iter().take(4).enumerate() {
            self.text(mx0 + pad, cy + s(7.0) + i as f32 * s(16.5), line, body_font, BODY_TEXT);
        }
        cy += sum_lines.len().min(4) as f32 * s(16.5) + s(12.0);

        let sb_y1 = (cy + steps_box_h).min(by0 - s(12.0));
        if sb_y1 > cy + s(34.0) {
            self.rounded_rect(mx0 + pad, cy, mx1 - pad, sb_y1, card_r, (0x1B, 0x11, 0x24), 0.98);
            self.rounded_outline(mx0 + pad, cy, mx1 - pad, sb_y1, card_r, one, BORDER_SUBTLE, 1.0);
            self.text(mx0 + pad + s(12.0), cy + s(16.0), "WHAT TO DO", (HEAD_FACE, px(11.5), 700), accent);
            let mut sy = cy + s(34.0);
            for (idx, lines) in wrapped_steps.iter().enumerate() {
                if sy + s(14.0) > sb_y1 - s(4.0) {
                    break;
                }
                let num = format!("{}", idx + 1);
                let nc_x = mx0 + pad + s(19.0);
                let nc_y = sy + s(2.0);
                self.rounded_rect(nc_x - s(8.5), nc_y - s(8.5), nc_x + s(8.5), nc_y + s(8.5), tag_r, accent_bg, 0.98);
                self.rounded_outline(nc_x - s(8.5), nc_y - s(8.5), nc_x + s(8.5), nc_y + s(8.5), tag_r, one, accent, 0.7);
                self.text_center(nc_x, nc_y, &num, bold_font, accent);
                for (li, line) in lines.iter().take(4).enumerate() {
                    let ly = sy + s(2.0) + li as f32 * s(16.5);
                    if ly + s(8.0) > sb_y1 {
                        break;
                    }
                    self.text(mx0 + pad + s(35.0), ly, line, step_font, WHITE);
                }
                sy += (lines.len().min(4) as f32 * s(16.5)).max(s(20.0)) + s(8.0);
            }
        }

        let btn_font = (BODY_FACE, px(11.8), 700);
        let mut rx = mx1 - pad;
        if let Some((lbl, act)) = info.primary {
            let bw = self.width(&lbl, btn_font) + s(24.0);
            let bx0 = rx - bw;
            let hov = ui.hover_action == Some(act);
            self.rounded_rect(bx0, by0, rx, by1, card_r, if hov { PINK_HOVER } else { PINK }, 0.99);
            self.rounded_outline(bx0, by0, rx, by1, card_r, one, PEACH_HI, 0.85);
            self.text_center((bx0 + rx) * 0.5, (by0 + by1) * 0.5, &lbl, btn_font, WHITE);
            hits.push(HitRect { x0: bx0, y0: by0, x1: rx, y1: by1, action: act, row_idx: None });
            rx = bx0 - s(8.0);
        }
        if let Some((lbl, act)) = info.secondary {
            let bw = self.width(&lbl, btn_font) + s(22.0);
            let bx0 = rx - bw;
            let hov = ui.hover_action == Some(act);
            self.rounded_rect(bx0, by0, rx, by1, card_r, if hov { ELEV_BG } else { CARD_TOP }, 0.98);
            self.rounded_outline(bx0, by0, rx, by1, card_r, one, if hov { PINK } else { BORDER_HOVER }, 1.0);
            self.text_center((bx0 + rx) * 0.5, (by0 + by1) * 0.5, &lbl, btn_font, WHITE);
            hits.push(HitRect { x0: bx0, y0: by0, x1: rx, y1: by1, action: act, row_idx: None });
            rx = bx0 - s(8.0);
        }
        let cl_lbl = "Close";
        let cl_w = self.width(cl_lbl, btn_font) + s(24.0);
        let cl_x0 = rx - cl_w;
        let cl_hov = ui.hover_action == Some(Action::CloseSetupGuide);
        self.rounded_rect(cl_x0, by0, rx, by1, card_r, if cl_hov { ELEV_BG } else { RECESS_BG }, 0.98);
        self.rounded_outline(cl_x0, by0, rx, by1, card_r, one, if cl_hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);
        self.text_center((cl_x0 + rx) * 0.5, (by0 + by1) * 0.5, cl_lbl, btn_font, BODY_TEXT);
        hits.push(HitRect { x0: cl_x0, y0: by0, x1: rx, y1: by1, action: Action::CloseSetupGuide, row_idx: None });
    }

    /// Foolproof modal for resetting Hurricane's compiled shader cache (and optionally
    /// the Windows / AMD / NVIDIA / Intel GPU driver shader cache).
    fn paint_shader_cache_modal(&mut self, hw: &HardwareInfo, ui: &UiState, k: f32, hits: &mut Vec<HitRect>) {
        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        let px = |v: f32| (v * k).round().max(9.0) as u32;
        let one = s(1.0).max(1.0);
        let card_r = s(4.0);
        let tag_r = s(3.0);

        self.fill(0.0, 0.0, fw, fh, (0x08, 0x04, 0x0D), 0.82);

        let mw = s(560.0).min(fw - s(40.0));
        let pad = s(20.0);
        let box_w = mw - pad * 2.0;
        let body_font = (BODY_FACE, px(12.0), 400);
        let intro = "Use this if you see flickering, weird lighting, or just updated your GPU driver. Your saves, mods, and settings are NEVER deleted. Next launch will rebuild shaders once (takes a few minutes).";
        let intro_lines = self.wrap(intro, body_font, box_w);

        let (gpu_short, tip) = match hw.vendor {
            crate::hw::GpuVendor::Amd => (
                "AMD",
                "Manual AMD way: open AMD Software: Adrenalin Edition → Gaming → Graphics → Reset Shader Cache → Perform Reset.",
            ),
            crate::hw::GpuVendor::Nvidia => (
                "NVIDIA",
                "Tip: in NVIDIA Control Panel → Manage 3D Settings → Shader Cache Size, pick Unlimited (or 100 GB) and click Apply.",
            ),
            crate::hw::GpuVendor::Intel => (
                "Intel",
                "Safe to run whenever lighting glitches appear after an Intel Arc driver update.",
            ),
            crate::hw::GpuVendor::Other => (
                "GPU",
                "Full Reset also wipes Windows DirectX shader cache (other games may briefly recompile once).",
            ),
        };
        let rows_txt = [
            "• Reset Game Cache — clears only Hurricane's shaders (try this first).".to_owned(),
            format!("• Full Reset (+ {gpu_short} Cache) — also clears {gpu_short} & Windows driver cache (skips locked files)."),
            tip.to_owned(),
        ];
        let wrapped_rows: Vec<Vec<String>> = rows_txt
            .iter()
            .map(|txt| self.wrap(txt, body_font, box_w - s(24.0)))
            .collect();

        let line_h = s(17.0);
        let intro_h = intro_lines.len().min(4) as f32 * line_h;
        let rows_h: f32 = wrapped_rows
            .iter()
            .map(|ls| ls.len().min(3) as f32 * line_h + s(6.0))
            .sum();
        let inner_box_h = s(14.0) + rows_h + s(10.0);
        let mh = (s(72.0) + intro_h + s(14.0) + inner_box_h + s(66.0)).min(fh - s(28.0));

        let mx0 = ((fw - mw) * 0.5).max(s(14.0));
        let my0 = ((fh - mh) * 0.5).max(s(14.0));
        let mx1 = mx0 + mw;
        let my1 = my0 + mh;

        self.rounded_rect(mx0, my0, mx1, my1, card_r, MODAL_BG, 0.99);
        self.rounded_outline(mx0, my0, mx1, my1, card_r, one, (0x7D, 0x55, 0x3B), 1.0);
        self.fill_top_accent_clipped(mx0, my0, mx1, my1, card_r, s(2.5).max(2.0), AMBER, PINK, 1.0);

        let badge_sz = s(30.0);
        self.rounded_rect(mx0 + pad, my0 + s(18.0), mx0 + pad + badge_sz, my0 + s(18.0) + badge_sz, tag_r, AMBER_BG, 0.98);
        self.rounded_outline(mx0 + pad, my0 + s(18.0), mx0 + pad + badge_sz, my0 + s(18.0) + badge_sz, tag_r, one, AMBER, 0.85);
        self.text_center(mx0 + pad + badge_sz * 0.5, my0 + s(18.0) + badge_sz * 0.5, "!", (HEAD_FACE, px(17.0), 700), AMBER);

        let tx = mx0 + pad + badge_sz + s(12.0);
        self.text(tx, my0 + s(25.0), "SAFE MAINTENANCE", (HEAD_FACE, px(11.5), 700), AMBER);
        self.text(tx, my0 + s(41.0), "Reset Shader Cache", (HEAD_FACE, px(17.5), 700), WHITE);
        self.fill(mx0 + pad, my0 + s(58.0), mx1 - pad, my0 + s(58.0) + one, BORDER_SUBTLE, 1.0);

        let mut cy = my0 + s(72.0);
        for (i, line) in intro_lines.iter().take(4).enumerate() {
            self.text(mx0 + pad, cy + s(6.0) + i as f32 * line_h, line, body_font, BODY_TEXT);
        }
        cy += intro_h + s(12.0);

        let btn_h = s(32.0);
        let by1 = my1 - s(16.0);
        let by0 = by1 - btn_h;
        let b_y0 = cy;
        let b_y1 = (b_y0 + inner_box_h).min(by0 - s(14.0));
        self.rounded_rect(mx0 + pad, b_y0, mx1 - pad, b_y1, card_r, (0x1B, 0x11, 0x24), 0.98);
        self.rounded_outline(mx0 + pad, b_y0, mx1 - pad, b_y1, card_r, one, BORDER_SUBTLE, 1.0);

        let mut sy = b_y0 + s(18.0);
        for (idx, lines) in wrapped_rows.iter().enumerate() {
            let col = if idx == 2 { LILAC } else { WHITE };
            for line in lines.iter().take(3) {
                if sy + s(8.0) > b_y1 {
                    break;
                }
                self.text(mx0 + pad + s(12.0), sy, line, body_font, col);
                sy += line_h;
            }
            sy += s(6.0);
        }
        let btn_font = (BODY_FACE, px(11.6), 700);
        let mut rx = mx1 - pad;

        let ok_lbl = "Reset Game Cache";
        let ok_w = self.width(ok_lbl, btn_font) + s(20.0);
        let ok_x0 = rx - ok_w;
        let ok_hov = ui.hover_action == Some(Action::ClearShaderCache);
        self.rounded_rect(ok_x0, by0, rx, by1, card_r, if ok_hov { PINK_HOVER } else { PINK }, 0.99);
        self.rounded_outline(ok_x0, by0, rx, by1, card_r, one, PEACH_HI, 0.85);
        self.text_center((ok_x0 + rx) * 0.5, (by0 + by1) * 0.5, ok_lbl, btn_font, WHITE);
        hits.push(HitRect { x0: ok_x0, y0: by0, x1: rx, y1: by1, action: Action::ClearShaderCache, row_idx: None });
        rx = ok_x0 - s(8.0);

        let full_lbl = format!("Full Reset (+ {gpu_short} Cache)");
        let full_w = self.width(&full_lbl, btn_font) + s(20.0);
        let full_x0 = rx - full_w;
        let full_hov = ui.hover_action == Some(Action::ClearGameAndDriverCache);
        self.rounded_rect(full_x0, by0, rx, by1, card_r, if full_hov { AMBER } else { AMBER_BG }, 0.98);
        self.rounded_outline(full_x0, by0, rx, by1, card_r, one, AMBER, 0.90);
        self.text_center((full_x0 + rx) * 0.5, (by0 + by1) * 0.5, &full_lbl, btn_font, if full_hov { SELECT_INK } else { AMBER });
        hits.push(HitRect { x0: full_x0, y0: by0, x1: rx, y1: by1, action: Action::ClearGameAndDriverCache, row_idx: None });
        rx = full_x0 - s(8.0);

        let ca_lbl = "Cancel";
        let ca_w = self.width(ca_lbl, btn_font) + s(20.0);
        let ca_x0 = rx - ca_w;
        let ca_hov = ui.hover_action == Some(Action::CloseShaderCacheModal);
        self.rounded_rect(ca_x0, by0, rx, by1, card_r, if ca_hov { ELEV_BG } else { RECESS_BG }, 0.98);
        self.rounded_outline(ca_x0, by0, rx, by1, card_r, one, if ca_hov { BORDER_HOVER } else { BORDER_SUBTLE }, 1.0);
        self.text_center((ca_x0 + rx) * 0.5, (by0 + by1) * 0.5, ca_lbl, btn_font, BODY_TEXT);
        hits.push(HitRect { x0: ca_x0, y0: by0, x1: rx, y1: by1, action: Action::CloseShaderCacheModal, row_idx: None });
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

        // Precision 4px drop shadow + unified deep-plum modal shell
        let mr = s(4.5);
        let mclip = (mx0, my0, mx1, my1, mr);
        self.rounded_rect(mx0 + s(7.0), my0 + s(9.0), mx1 + s(7.0), my1 + s(9.0), s(5.0), (0x05, 0x01, 0x0A), 0.65);
        self.rounded_rect_grad_y(mx0, my0, mx1, my1, mr, MODAL_BG, CARD_BOT, 0.98);

        // Modal Header (clipped cleanly inside top corners)
        self.fill_grad_y_clipped(mx0, my0, mx1, my0 + mhdr_h, mclip, BAR_TOP, BAR_BOT, 0.98);
        self.fill(mx0 + one, my0 + mhdr_h - one, mx1 - one, my0 + mhdr_h, BORDER_SUBTLE, 1.0);

        let close_w = s(66.0);
        let close_h = s(24.0);
        let close_x1 = mx1 - s(14.0);
        let close_x0 = close_x1 - close_w;
        let close_y0 = my0 + s(16.0);
        let close_y1 = close_y0 + close_h;
        let close_hov = ui.hover_action == Some(Action::ClosePicker);
        self.rounded_rect(close_x0, close_y0, close_x1, close_y1, s(3.5), if close_hov { TAB_ACTIVE } else { PILL_BG }, 0.98);
        self.rounded_outline(close_x0, close_y0, close_x1, close_y1, s(3.5), one, if close_hov { PINK } else { BORDER_HOVER }, 1.0);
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
        let row_r = s(3.5);
        for (slot, idx) in (picker.scroll..end_idx).enumerate() {
            let opt = &meta.options[idx];
            let iy0 = vp_y0 + slot as f32 * eff_item_h;
            let iy1 = iy0 + eff_item_h;
            let imid = (iy0 + iy1) * 0.5;
            let focused = idx == picker.focused;
            let hovered = ui.hover_action == Some(Action::PickerPick(idx));
            let rx0 = list_x0 + s(6.0);
            let rx1 = list_x1 - s(6.0);
            let ry0 = iy0 + s(1.5);
            let ry1 = iy1 - s(2.0);

            if focused {
                self.rounded_rect_grad_h(rx0, ry0, rx1, ry1, row_r, ROW_SEL_L, ROW_SEL_R, 0.97);
                self.rounded_outline(rx0, ry0, rx1, ry1, row_r, one, PINK, 0.56);
                self.fill_grad_y_clipped(
                    rx0,
                    ry0,
                    rx0 + s(4.0).max(2.5),
                    ry1,
                    (rx0, ry0, rx1, ry1, row_r),
                    PINK,
                    PEACH,
                    1.0,
                );
            } else if hovered {
                self.rounded_rect(rx0, ry0, rx1, ry1, row_r, ROW_HOV, 0.90);
                self.rounded_outline(rx0, ry0, rx1, ry1, row_r, one, WHITE, 0.14);
            } else if opt.is_current {
                self.rounded_rect(rx0, ry0, rx1, ry1, row_r, PILL_BG, 0.52);
            } else {
                self.fill(rx0 + s(4.0), iy1 - one, rx1 - s(4.0), iy1, WHITE, 0.06);
            }

            let dot_x = list_x0 + s(18.0);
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
                self.rounded_rect(bx0, by0, right_edge, by0 + bh, s(5.0), bbg, 0.96);
                self.rounded_outline(bx0, by0, right_edge, by0 + bh, s(5.0), one, bfg, 0.58);
                self.text_center((bx0 + right_edge) * 0.5, imid, badge, bdg_font, bfg);
                right_edge = bx0 - s(10.0);
            }

            let lx = list_x0 + s(31.0);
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
            self.rounded_rect(sx0 + s(6.0), track_y0, sx1 - s(5.0), track_y1, s(4.0), TRACK_BG, 0.90);
            self.rounded_rect(sx0 + s(6.0), thumb_y0, sx1 - s(5.0), thumb_y0 + thumb_h, s(4.0), PINK, 0.88);

            let page = (PICKER_VISIBLE_ROWS as i32 - 1).max(1);
            if thumb_y0 > track_y0 + 1.0 {
                hits.push(HitRect { x0: sx0, y0: track_y0, x1: sx1, y1: thumb_y0, action: Action::PickerScroll(-page), row_idx: None });
            }
            if thumb_y0 + thumb_h < track_y1 - 1.0 {
                hits.push(HitRect { x0: sx0, y0: thumb_y0 + thumb_h, x1: sx1, y1: track_y1, action: Action::PickerScroll(page), row_idx: None });
            }
        }

        // Modal Footer (clipped cleanly inside bottom rounded corners)
        let fy0 = vp_y1;
        let fmid = (fy0 + my1) * 0.5;
        self.fill_grad_y_clipped(mx0, fy0, mx1, my1, mclip, MODAL_FOOT, MODAL_FOOT, 0.98);
        self.fill(mx0 + one, fy0, mx1 - one, fy0 + one, WHITE, 0.12);

        let mut right_btn_x = mx1 - s(14.0);
        if let Some(confirm_lbl) = meta.confirm_label {
            let cw = s(142.0);
            let ch = s(28.0);
            let cx0 = right_btn_x - cw;
            let cy0 = fmid - ch * 0.5;
            let chov = ui.hover_action == Some(Action::PickerConfirm);
            let (cl, cr) = if chov { (PINK_HOVER, PEACH_HI) } else { (PINK, PEACH) };
            self.rounded_rect_grad_h(cx0, cy0, right_btn_x, cy0 + ch, s(3.5), cl, cr, 1.0);
            self.rounded_outline(cx0, cy0, right_btn_x, cy0 + ch, s(3.5), one, PEACH_HI, if chov { 0.85 } else { 0.55 });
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

        // Unbroken outer SDF rim + clipped coral->peach top cap over header/footer seams.
        self.rounded_outline(mx0, my0, mx1, my1, mr, one, PINK, 0.44);
        self.fill_top_accent_clipped(mx0, my0, mx1, my1, mr, s(3.2).max(2.0), PINK, PEACH, 1.0);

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

        // Precision 4px shadow + unified deep-plum modal body
        let mr = s(4.5);
        let mclip = (mx0, my0, mx1, my1, mr);
        self.rounded_rect(mx0 + s(8.0), my0 + s(10.0), mx1 + s(8.0), my1 + s(10.0), s(5.0), (0x05, 0x01, 0x0A), 0.68);
        self.rounded_rect_grad_y(mx0, my0, mx1, my1, mr, MODAL_BG, CARD_BOT, 0.99);

        // Header (clipped cleanly inside top corners)
        self.fill_grad_y_clipped(mx0, my0, mx1, my0 + mhdr_h, mclip, BAR_TOP, BAR_BOT, 0.98);
        self.fill(mx0 + one, my0 + mhdr_h - one, mx1 - one, my0 + mhdr_h, BORDER_SUBTLE, 1.0);

        let close_w = s(66.0);
        let close_h = s(24.0);
        let close_x1 = mx1 - s(16.0);
        let close_x0 = close_x1 - close_w;
        let close_y0 = my0 + s(16.0);
        let close_y1 = close_y0 + close_h;
        let close_hov = ui.hover_action == Some(Action::CloseUpdatePopup);
        self.rounded_rect(close_x0, close_y0, close_x1, close_y1, s(3.5), if close_hov { TAB_ACTIVE } else { PILL_BG }, 0.98);
        self.rounded_outline(close_x0, close_y0, close_x1, close_y1, s(3.5), one, if close_hov { PINK } else { BORDER_HOVER }, 1.0);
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
        self.rounded_rect(ver_x0, ver_y0, ver_x1, ver_y0 + ver_h, s(5.0), MINT_BG, 0.98);
        self.rounded_outline(ver_x0, ver_y0, ver_x1, ver_y0 + ver_h, s(5.0), one, MINT, 0.65);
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
        self.rounded_rect(box_x0, box_y0, box_x1, box_y1, s(4.0), RECESS_BG, 0.95);
        self.rounded_outline(box_x0, box_y0, box_x1, box_y1, s(4.0), one, BORDER_SUBTLE, 1.0);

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
                        self.rounded_rect(text_x, ly - s(6.5), text_x + s(3.0).max(2.0), ly + s(6.5), s(1.5), PINK, 0.95);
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
            self.rounded_rect(sx0 + s(6.0), track_y0, sx1 - s(5.0), track_y1, s(4.0), TRACK_BG, 0.90);
            self.rounded_rect(sx0 + s(6.0), thumb_y0, sx1 - s(5.0), thumb_y0 + thumb_h, s(4.0), MINT, 0.86);

            let page = (vis_lines as i32 - 2).max(1);
            if thumb_y0 > track_y0 + 1.0 {
                hits.push(HitRect { x0: sx0, y0: track_y0, x1: sx1, y1: thumb_y0, action: Action::UpdatePopupScroll(-page), row_idx: None });
            }
            if thumb_y0 + thumb_h < track_y1 - 1.0 {
                hits.push(HitRect { x0: sx0, y0: thumb_y0 + thumb_h, x1: sx1, y1: track_y1, action: Action::UpdatePopupScroll(page), row_idx: None });
            }
        }

        // Modal Footer (clipped cleanly inside bottom rounded corners)
        let fy0 = my1 - mfoot_h;
        let fmid = (fy0 + my1) * 0.5;
        self.fill_grad_y_clipped(mx0, fy0, mx1, my1, mclip, MODAL_FOOT, MODAL_FOOT, 0.98);
        self.fill(mx0 + one, fy0, mx1 - one, fy0 + one, WHITE, 0.12);

        let btn_h = s(32.0);
        let btn_y0 = fmid - btn_h * 0.5;
        let btn_y1 = btn_y0 + btn_h;
        let btn_font = (HEAD_FACE, px(13.5), 700);
        let mut rx = mx1 - s(16.0);

        // Primary CTA: UPDATE NOW (bright mint-to-highlight gradient)
        let upd_w = s(142.0);
        let upd_x0 = rx - upd_w;
        let upd_hov = ui.hover_action == Some(Action::InstallUpdate);
        let (ml, mr_col) = if upd_hov { (MINT_HI, WHITE) } else { (MINT, MINT_HI) };
        self.rounded_rect_grad_h(upd_x0, btn_y0, rx, btn_y1, s(3.5), ml, mr_col, 1.0);
        self.rounded_outline(upd_x0, btn_y0, rx, btn_y1, s(3.5), one, WHITE, if upd_hov { 0.72 } else { 0.42 });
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
        self.rounded_rect(gh_x0, btn_y0, rx, btn_y1, s(3.5), if gh_hov { TAB_ACTIVE } else { PILL_BG }, 0.96);
        self.rounded_outline(gh_x0, btn_y0, rx, btn_y1, s(3.5), one, if gh_hov { PINK } else { BORDER_HOVER }, 1.0);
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
        self.rounded_rect(lat_x0, btn_y0, rx, btn_y1, s(3.5), if lat_hov { TAB_ACTIVE } else { PILL_BG }, 0.94);
        self.rounded_outline(lat_x0, btn_y0, rx, btn_y1, s(3.5), one, if lat_hov { PINK } else { BORDER_SUBTLE }, 1.0);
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

        // Unbroken outer SDF rim + clipped mint->mint_hi top accent cap.
        self.rounded_outline(mx0, my0, mx1, my1, mr, one, MINT, 0.55);
        self.fill_top_accent_clipped(mx0, my0, mx1, my1, mr, s(3.4).max(2.0), MINT, MINT_HI, 1.0);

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

fn short_version_tag(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((_, ver)) = trimmed.split_once('-') {
        let ver = ver.trim();
        if !ver.is_empty() {
            return if ver.starts_with('V') {
                format!("v{}", &ver[1..])
            } else {
                ver.to_owned()
            };
        }
    }
    trimmed.to_owned()
}

fn rounded_rect_sdf(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = ((x1 - x0) * 0.5 - r).max(0.0);
    let hy = ((y1 - y0) * 0.5 - r).max(0.0);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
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

#[allow(dead_code)]
fn quad_bezier((x0, y0): (f32, f32), (cx, cy): (f32, f32), (x1, y1): (f32, f32), t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    (u * u * x0 + 2.0 * u * t * cx + t * t * x1, u * u * y0 + 2.0 * u * t * cy + t * t * y1)
}

#[allow(dead_code, clippy::too_many_arguments)]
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

#[allow(dead_code, clippy::too_many_arguments)]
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

struct SetupGuideInfo {
    level: crate::setup::CheckLevel,
    title: String,
    summary: String,
    steps: Vec<String>,
    primary: Option<(String, Action)>,
    secondary: Option<(String, Action)>,
}

fn build_setup_guide(
    row_id: RowId,
    cfg: &LauncherConfig,
    hw: &HardwareInfo,
    heap: HeapStatus,
    setup: &crate::setup::PcSetupReport,
) -> SetupGuideInfo {
    use crate::hw::GpuVendor;
    use crate::setup::CheckLevel;

    match row_id {
        RowId::SetupVendorRuntime => match hw.vendor {
            GpuVendor::Nvidia => {
                let lvl = setup.vendor_runtime_level(hw, heap);
                match heap {
                    HeapStatus::Ok(mb) => SetupGuideInfo {
                        level: lvl,
                        title: format!("NVIDIA Shader Heap Ready ({mb} MiB)"),
                        summary: "Your NVIDIA shader heap is already raised for Hurricane. You're all set here.".into(),
                        steps: vec![
                            "Optional: open NVIDIA Control Panel → Manage 3D Settings → Shader Cache Size → set to Unlimited (or 100 GB) → click Apply.".into(),
                            "If you ever see visual glitches after a driver update, use Reset Shader Cache below.".into(),
                        ],
                        primary: None,
                        secondary: Some(("Reset Shader Cache".into(), Action::OpenShaderCacheModal)),
                    },
                    HeapStatus::Low(mb) => SetupGuideInfo {
                        level: lvl,
                        title: format!("NVIDIA Shader Heap Too Low ({mb} MiB)"),
                        summary: "NVIDIA limits each app's shader heap to 512 MiB by default, which can cause random crashes (0x887A0005) while playing. Raising it takes one click and one Windows permission prompt.".into(),
                        steps: vec![
                            "Click Fix Automatically below, then click Yes on the Windows Admin popup.".into(),
                            "Wait a second — Hurricane will re-check automatically and update this row to OK.".into(),
                            "Optional (helps stuttering too): open NVIDIA Control Panel → Manage 3D Settings → Shader Cache Size → set to Unlimited (or 100 GB) → Apply.".into(),
                        ],
                        primary: Some(("Fix Automatically".into(), Action::FixNvidiaHeap)),
                        secondary: Some(("Reset Shader Cache".into(), Action::OpenShaderCacheModal)),
                    },
                    _ => SetupGuideInfo {
                        level: lvl,
                        title: "NVIDIA Shader Heap Not Verified".into(),
                        summary: "Hurricane couldn't read your NVIDIA driver profile automatically. You can apply the recommended shader heap in one click.".into(),
                        steps: vec![
                            "Click Fix Automatically below, then click Yes on the Windows Admin popup.".into(),
                            "If the popup doesn't work, make sure your NVIDIA driver is installed and try launching Hurricane once as Administrator.".into(),
                            "Optional: in NVIDIA Control Panel → Manage 3D Settings → Shader Cache Size, pick Unlimited (or 100 GB) → Apply.".into(),
                        ],
                        primary: Some(("Fix Automatically".into(), Action::FixNvidiaHeap)),
                        secondary: Some(("Reset Shader Cache".into(), Action::OpenShaderCacheModal)),
                    },
                }
            }
            GpuVendor::Amd => {
                let lvl = setup.vendor_runtime_level(hw, heap);
                if !setup.runtime_missing.is_empty() {
                    SetupGuideInfo {
                        level: lvl,
                        title: "Missing AMD / Runtime Files".into(),
                        summary: format!(
                            "Some bundled files are missing from your Hurricane folder: {}. AMD GPUs do NOT need NVIDIA's shader heap fix.",
                            setup.runtime_missing.join(", ")
                        ),
                        steps: vec![
                            "Click Download Release below and grab the Hurricane portable ZIP (not just the tiny update ZIP).".into(),
                            "Extract the missing bin\\ folders (like bin\\fsr\\ or bin\\D3D12\\) into your Hurricane folder.".into(),
                            "Come back and click Rescan. Your saves, mods, and settings won't be touched.".into(),
                        ],
                        primary: Some(("Download Release".into(), Action::OpenReleasePage)),
                        secondary: Some(("Open Folder".into(), Action::OpenRoot)),
                    }
                } else if !setup.amd_antilag2_dll {
                    SetupGuideInfo {
                        level: lvl,
                        title: "Update AMD Adrenalin Driver".into(),
                        summary: "Your bundled FSR files are OK, but amdxc64.dll (AMD Anti-Lag 2) was not found in Windows. Updating your AMD driver enables lower input lag and cleaner shaders.".into(),
                        steps: vec![
                            "Click Get AMD Drivers below and install the latest AMD Software: Adrenalin Edition for your GPU.".into(),
                            "Restart your PC after installing the driver.".into(),
                            "After updating, click Reset Shader Cache below (or inside Adrenalin → Gaming → Graphics → Reset Shader Cache).".into(),
                        ],
                        primary: Some(("Get AMD Drivers".into(), Action::OpenGpuDriverPage)),
                        secondary: Some(("Reset Shader Cache".into(), Action::OpenShaderCacheModal)),
                    }
                } else {
                    SetupGuideInfo {
                        level: lvl,
                        title: "AMD Graphics & Shader Cache".into(),
                        summary: "Your AMD FSR files and Adrenalin Anti-Lag 2 driver are ready. AMD GPUs do NOT need NVIDIA's shader heap fix.".into(),
                        steps: vec![
                            "If you see flickering or just updated Adrenalin, click Reset Shader Cache below (keeps saves & settings).".into(),
                            "Or do it inside AMD Software: Adrenalin Edition → Gaming → Graphics → scroll down to Reset Shader Cache → Perform Reset.".into(),
                            "Your next game launch will rebuild shaders once (takes a few minutes).".into(),
                        ],
                        primary: Some(("Reset Shader Cache".into(), Action::OpenShaderCacheModal)),
                        secondary: None,
                    }
                }
            }
            _ => {
                let lvl = setup.vendor_runtime_level(hw, heap);
                SetupGuideInfo {
                    level: lvl,
                    title: if setup.runtime_missing.is_empty() {
                        "Graphics Runtimes Ready".into()
                    } else {
                        "Missing Graphics Runtime Files".into()
                    },
                    summary: if setup.runtime_missing.is_empty() {
                        "All DirectX 12, SDL3, and upscaler DLLs are present and ready.".into()
                    } else {
                        format!("Missing files: {}.", setup.runtime_missing.join(", "))
                    },
                    steps: if setup.runtime_missing.is_empty() {
                        vec!["If lighting ever glitches after a driver update, click Reset Shader Cache below.".into()]
                    } else {
                        vec![
                            "Click Download Release below and download the Hurricane portable ZIP.".into(),
                            "Extract the bin\\ folder into your Hurricane folder, then click Rescan.".into(),
                        ]
                    },
                    primary: if setup.runtime_missing.is_empty() {
                        Some(("Reset Shader Cache".into(), Action::OpenShaderCacheModal))
                    } else {
                        Some(("Download Release".into(), Action::OpenReleasePage))
                    },
                    secondary: (!setup.runtime_missing.is_empty()).then(|| ("Open Folder".into(), Action::OpenRoot)),
                }
            }
        },
        RowId::SetupShaders => {
            let lvl = setup.shaders_level();
            if setup.shader_defines_nonempty {
                SetupGuideInfo {
                    level: lvl,
                    title: "Leftover Shader Config File Found".into(),
                    summary: "An old bin\\shader-replace\\shader-replace.defines file was found (usually left over from another build or shader pack). It can break lighting or shadows.".into(),
                    steps: vec![
                        "Click Remove Bad File below — Hurricane deletes only that one leftover file.".into(),
                        "Your saves, mods, and shader cache are completely untouched.".into(),
                    ],
                    primary: Some(("Remove Bad File".into(), Action::CleanShaderDefines)),
                    secondary: Some(("Open Shaders Folder".into(), Action::OpenShadersFolder)),
                }
            } else if !setup.shader_foreign_dirs.is_empty() {
                SetupGuideInfo {
                    level: lvl,
                    title: "Extra Folder Inside Shaders".into(),
                    summary: format!(
                        "Found unexpected folder(s) inside bin\\shader-replace\\: {}. Third-party shader packs can cause visual bugs or crashes.",
                        setup.shader_foreign_dirs.join(", ")
                    ),
                    steps: vec![
                        "Click Open Shaders Folder below.".into(),
                        format!("Delete or move out: {} (keep heap-2097152, nvidia-od, and nvidia-float4).", setup.shader_foreign_dirs.join(", ")),
                        "Come back here and click Rescan.".into(),
                    ],
                    primary: Some(("Open Shaders Folder".into(), Action::OpenShadersFolder)),
                    secondary: Some(("Reset Shader Cache".into(), Action::OpenShaderCacheModal)),
                }
            } else if setup.shader_dxil_count == 0 || setup.shader_heap_count == 0 {
                SetupGuideInfo {
                    level: lvl,
                    title: "Shader Replacement Files Missing".into(),
                    summary: "Hurricane's bin\\shader-replace\\ folder is missing or incomplete. Without it, shadows and lighting won't look right.".into(),
                    steps: vec![
                        "Click Download Update ZIP below and download the newest Hurricane-...-update.zip from GitHub.".into(),
                        "Drag and drop that ZIP file straight onto this Hurricane window — it updates bin\\shader-replace\\ automatically.".into(),
                        "Click Rescan. Your saves, mods, and settings are never touched.".into(),
                    ],
                    primary: Some(("Download Update ZIP".into(), Action::OpenReleasePage)),
                    secondary: Some(("Open Shaders Folder".into(), Action::OpenShadersFolder)),
                }
            } else {
                SetupGuideInfo {
                    level: lvl,
                    title: "Shader Files Look Good".into(),
                    summary: format!(
                        "All {} Hurricane shader files ({} large-heap variants) are in place with no extra packs detected.",
                        setup.shader_dxil_count, setup.shader_heap_count
                    ),
                    steps: vec![
                        "Nothing to fix here! If you ever want a fresh shader compile after a GPU driver update, click Reset Shader Cache below.".into(),
                    ],
                    primary: None,
                    secondary: Some(("Reset Shader Cache".into(), Action::OpenShaderCacheModal)),
                }
            }
        }
        RowId::SetupPagefile => {
            let lvl = setup.pagefile_level(hw);
            if lvl == CheckLevel::Fix {
                SetupGuideInfo {
                    level: lvl,
                    title: format!("Windows Virtual Memory Too Low ({} GB)", hw.commit_gb),
                    summary: "Your Windows pagefile is manually capped below 48 GB. The game can crash or freeze when loading busy areas. Letting Windows manage it fixes this automatically.".into(),
                    steps: vec![
                        "Click Fix Automatically below, then click Yes on the Windows Admin popup.".into(),
                        "Restart your PC once so Windows applies the new setting.".into(),
                        "Manual way: click Windows Settings below → Advanced tab → Virtual Memory → Change → check 'Automatically manage paging file size for all drives' → OK → restart PC.".into(),
                    ],
                    primary: Some(("Fix Automatically".into(), Action::FixPagefileAuto)),
                    secondary: Some(("Windows Settings".into(), Action::OpenWindowsPagefile)),
                }
            } else if lvl == CheckLevel::Warn {
                SetupGuideInfo {
                    level: lvl,
                    title: format!("Low Free Space on Windows Drive ({} GB)", setup.os_disk_free_gb),
                    summary: "Your pagefile is System Managed, but your C: drive has less than 20 GB free so Windows may not have room to expand virtual memory while playing.".into(),
                    steps: vec![
                        "Free up at least 20–30 GB on your C: drive (empty Recycle Bin, uninstall unused apps, or move big files).".into(),
                        "Click Rescan once done.".into(),
                    ],
                    primary: None,
                    secondary: Some(("Windows Settings".into(), Action::OpenWindowsPagefile)),
                }
            } else {
                SetupGuideInfo {
                    level: lvl,
                    title: "Windows Virtual Memory Ready".into(),
                    summary: format!("System managed / sufficient virtual memory ({} GB commit, {} GB RAM).", hw.commit_gb, hw.ram_gb),
                    steps: vec!["Nothing to do — Windows can expand virtual memory automatically while you play.".into()],
                    primary: None,
                    secondary: None,
                }
            }
        }
        RowId::SetupHags => {
            let lvl = setup.hags_level(hw);
            if lvl == CheckLevel::Warn {
                SetupGuideInfo {
                    level: lvl,
                    title: "GPU Scheduling (HAGS) Is Off".into(),
                    summary: "Windows Hardware-Accelerated GPU Scheduling is turned off. NVIDIA requires it for DLSS Frame Generation to run.".into(),
                    steps: vec![
                        "Click Fix Automatically below, then click Yes on the Windows Admin popup.".into(),
                        "Restart your PC once to turn it on.".into(),
                        "Manual way: click Windows Settings below → turn ON 'Hardware-accelerated GPU scheduling' → restart PC.".into(),
                    ],
                    primary: Some(("Fix Automatically".into(), Action::FixHagsEnable)),
                    secondary: Some(("Windows Settings".into(), Action::OpenWindowsGraphics)),
                }
            } else {
                SetupGuideInfo {
                    level: lvl,
                    title: "GPU Scheduling (HAGS) Ready".into(),
                    summary: if hw.vendor == GpuVendor::Nvidia {
                        "Hardware-Accelerated GPU Scheduling is turned on — ready for DLSS Frame Generation.".into()
                    } else {
                        "HAGS is optional on your GPU (Windows default works fine).".into()
                    },
                    steps: vec!["Nothing to change here.".into()],
                    primary: None,
                    secondary: None,
                }
            }
        }
        RowId::SetupGameFiles => {
            let lvl = setup.game_files_level(cfg);
            if !cfg.game_dir_valid() {
                SetupGuideInfo {
                    level: lvl,
                    title: "Select Your Game Folder".into(),
                    summary: "Hurricane doesn't know where your game folder is yet.".into(),
                    steps: vec![
                        "Click Browse Folder below.".into(),
                        "Pick the folder that contains game_scarlett_master.exe and click Select Folder.".into(),
                    ],
                    primary: Some(("Browse Folder".into(), Action::BrowseGameDir)),
                    secondary: None,
                }
            } else if !cfg.larp_exe_valid() {
                SetupGuideInfo {
                    level: lvl,
                    title: "Engine File Missing (bin\\larp-hurricane.exe)".into(),
                    summary: "Hurricane.exe can't find bin\\larp-hurricane.exe right next to it. This happens if you moved Hurricane.exe out of its folder or antivirus quarantined it.".into(),
                    steps: vec![
                        "Keep Hurricane.exe inside the extracted Hurricane folder next to the bin\\ folder.".into(),
                        "Check Windows Security → Protection history in case it was blocked, or download the update ZIP below and drop it onto this window.".into(),
                    ],
                    primary: Some(("Download Update ZIP".into(), Action::OpenReleasePage)),
                    secondary: Some(("Open Folder".into(), Action::OpenRoot)),
                }
            } else {
                SetupGuideInfo {
                    level: lvl,
                    title: "Game & Engine Files Ready".into(),
                    summary: "Both game_scarlett_master.exe and bin\\larp-hurricane.exe are verified on disk.".into(),
                    steps: vec!["You're ready to click PLAY.".into()],
                    primary: None,
                    secondary: Some(("Open Folder".into(), Action::OpenRoot)),
                }
            }
        }
        RowId::SetupGraphicsHealth => {
            let lvl = setup.graphics_health_level(cfg);
            if !cfg.risky_shadow_overrides.is_empty() {
                SetupGuideInfo {
                    level: lvl,
                    title: "Risky Shadow or TAA Setting Active".into(),
                    summary: format!("Found risky override(s): {}. These can cause dark blocky shadows or broken edges.", cfg.risky_shadow_overrides.join(", ")),
                    steps: vec![
                        "Click Reset to Standard below to restore clean console graphics defaults.".into(),
                        "Your saves, mods, resolution, and upscaler are NOT touched.".into(),
                    ],
                    primary: Some(("Reset to Standard".into(), Action::ResetConsoleDefaults)),
                    secondary: None,
                }
            } else {
                SetupGuideInfo {
                    level: lvl,
                    title: "Shadow & TAA Settings Clean".into(),
                    summary: "Your settings.ini is using safe standard shadow and TAA defaults.".into(),
                    steps: vec!["Nothing to change here.".into()],
                    primary: None,
                    secondary: None,
                }
            }
        }
        RowId::SetupControls => {
            let lvl = setup.controls_level(cfg);
            if lvl == CheckLevel::Warn {
                SetupGuideInfo {
                    level: lvl,
                    title: "Native PC Controls (TrueKeys) Missing".into(),
                    summary: "Native PC Controls are enabled, but bin\\truekeys\\ files are missing.".into(),
                    steps: vec![
                        "Click Restore TrueKeys below — Hurricane downloads the missing files automatically.".into(),
                        "If you're offline, download the latest Hurricane update ZIP and drop it onto this window.".into(),
                    ],
                    primary: Some(("Restore TrueKeys".into(), Action::RestoreTrueKeys)),
                    secondary: Some(("Download Update ZIP".into(), Action::OpenReleasePage)),
                }
            } else {
                SetupGuideInfo {
                    level: lvl,
                    title: "PC Controls Ready".into(),
                    summary: "Controls are ready. Both keyboard+mouse and controllers work — just move the mouse or press a controller button in-game to switch.".into(),
                    steps: vec![
                        "Press F10 in-game to open settings, or F9 to toggle the FPS counter.".into(),
                        "If your mouse cursor ever stays visible during gameplay, press F5 once to lock it again.".into(),
                    ],
                    primary: None,
                    secondary: None,
                }
            }
        }
        RowId::SetupRemappers => {
            let lvl = setup.remappers_level();
            if !setup.remappers.is_empty() {
                SetupGuideInfo {
                    level: lvl,
                    title: "Controller Remapper Running".into(),
                    summary: format!("Detected: {}. Running a remapper alongside Hurricane can cause double button presses.", setup.remappers.join(", ")),
                    steps: vec![
                        format!("Right-click {} in your Windows system tray (bottom-right near the clock) and click Exit/Close.", setup.remappers.join(" / ")),
                        "Hurricane supports Xbox, PlayStation, and Nintendo controllers natively — no remapper needed.".into(),
                        "Click Rescan to confirm.".into(),
                    ],
                    primary: Some(("Rescan".into(), Action::RescanPcSetup)),
                    secondary: None,
                }
            } else {
                SetupGuideInfo {
                    level: lvl,
                    title: "No Controller Conflicts".into(),
                    summary: "No conflicting controller remappers (DS4Windows, reWASD, etc.) are running.".into(),
                    steps: vec!["If Steam is open and buttons feel double-mapped, turn off Steam Input in Steam → Settings → Controller.".into()],
                    primary: None,
                    secondary: None,
                }
            }
        }
        RowId::SetupDriver => {
            let lvl = setup.driver_level();
            SetupGuideInfo {
                level: lvl,
                title: format!("{} Graphics Driver", hw.vendor.label()),
                summary: format!(
                    "Detected {} ({:.0} GB VRAM){}.",
                    hw.gpu_name,
                    hw.vram_gb().round(),
                    setup.driver_version.as_deref().map_or(String::new(), |v| format!(" — driver {v}"))
                ),
                steps: vec![
                    "Keep your GPU driver up to date for clean shader compilation and stable Frame Generation.".into(),
                    "After any GPU driver update, click Reset Shader Cache in PC Setup if lighting looks off.".into(),
                ],
                primary: None,
                secondary: Some(("Get GPU Drivers".into(), Action::OpenGpuDriverPage)),
            }
        }
        _ => {
            let lvl = setup.memory_disk_level(hw);
            SetupGuideInfo {
                level: lvl,
                title: if setup.runtime_missing.is_empty() {
                    "Memory, Disk & Runtimes".into()
                } else {
                    "Missing Core Runtime Files".into()
                },
                summary: if setup.runtime_missing.is_empty() {
                    format!("{} GB RAM ({} GB commit), {} GB free on the Hurricane drive, and all core DLLs verified.", hw.ram_gb, hw.commit_gb, setup.disk_free_gb)
                } else {
                    format!("Missing: {}.", setup.runtime_missing.join(", "))
                },
                steps: if setup.runtime_missing.is_empty() {
                    vec!["Keep at least 10 GB free on your Hurricane drive for shader caches and save backups.".into()]
                } else {
                    vec![
                        "Click Download Release below and grab the full Hurricane portable ZIP.".into(),
                        "Extract its bin\\ folder into your Hurricane folder, then click Rescan.".into(),
                    ]
                },
                primary: (!setup.runtime_missing.is_empty()).then(|| ("Download Release".into(), Action::OpenReleasePage)),
                secondary: (!setup.runtime_missing.is_empty()).then(|| ("Open Folder".into(), Action::OpenRoot)),
            }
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
            device_id: 0,
            vram_mb: 24_564,
            shared_vram_mb: 0,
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
                required_deps: vec!["vicehook".into()],
                missing_deps: Vec::new(),
                version: Some("v1.0".into()),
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
        ui.status_text = format!("Ready — {BUILD_TAG} · NVIDIA DLSS + Cool Thermal Defaults active");
        ui.status_is_error = false;

        // Verify unified HURRICANE | VICE sidebar navigation: all 6 sidebar tabs visible,
        // clean low row counts on Play & Graphics, and strict vendor isolation on AMD.
        assert_eq!(Tab::visible_tabs(false).len(), 6);
        assert_eq!(Tab::visible_tabs(true).len(), 6);
        assert_eq!(rows_for_tab(Tab::Play, &cfg, &hw).len(), 6);
        assert_eq!(rows_for_tab(Tab::Graphics, &cfg, &hw).len(), 8);
        assert_eq!(rows_for_tab(Tab::Builds, &cfg, &hw).len(), 7);

        let nv_adv = rows_for_tab(Tab::Advanced, &cfg, &hw);
        assert!(nv_adv.iter().any(|r| r.id == RowId::CaptureMode));
        assert!(nv_adv.iter().any(|r| r.id == RowId::MfgUnlocker));
        assert!(nv_adv.iter().any(|r| r.id == RowId::RayReconstruction));
        assert!(!nv_adv.iter().any(|r| r.id == RowId::ReflexSleep));
        assert!(!nv_adv.iter().any(|r| r.id == RowId::AntiLag2));

        let amd_hw = HardwareInfo {
            gpu_name: "AMD Radeon RX 9060 XT".into(),
            vendor: crate::hw::GpuVendor::Amd,
            device_id: 0,
            vram_mb: 16_191,
            shared_vram_mb: 0,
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
            let amd_adv = rows_for_tab(Tab::Advanced, &amd_cfg, &amd_hw);
            assert!(!amd_adv.iter().any(|r| r.id == RowId::MfgUnlocker));
            assert!(!amd_adv.iter().any(|r| r.id == RowId::RayReconstruction));
            assert!(!amd_adv.iter().any(|r| r.id == RowId::ReflexSleep));
            assert!(amd_adv.iter().any(|r| r.id == RowId::AntiLag2));

            for tab in [Tab::Play, Tab::Graphics, Tab::Advanced, Tab::Builds, Tab::Mods] {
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
            cfg.graphics_mode = crate::config::GraphicsMode::SeriesX;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_play_v71.ppm"));

            cfg.graphics_mode = crate::config::GraphicsMode::Custom;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_play_custom_v94.ppm"));
            cfg.graphics_mode = crate::config::GraphicsMode::SeriesX;

            ui.tab = Tab::Graphics;
            ui.selected = 2; // Frame-Rate Cap with thermal impact bar
            ui.picker = None;
            cfg.advanced_info = false;
            cfg.graphics_mode = crate::config::GraphicsMode::Custom;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_graphics_custom_v94.ppm"));
            cfg.graphics_mode = crate::config::GraphicsMode::SeriesX;

            ui.tab = Tab::Graphics;
            ui.selected = 4; // Upscaler Quality (Native AA warning)
            cfg.upscaler_mode = "native".into();
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_graphics_warn_v71.ppm"));
            cfg.upscaler_mode = "quality".into();

            ui.tab = Tab::Advanced;
            ui.selected = 0;
            cfg.advanced_info = true;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_advanced_v82.ppm"));
            cfg.advanced_info = false;

            ui.tab = Tab::Builds;
            ui.selected = 0;
            ui.picker = None;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_builds_v71.ppm"));

            ui.tab = Tab::Mods;
            ui.selected = 0;
            ui.list_scroll = 0;
            ui.mod_warning_accepted = false;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_mods_warn_v94.ppm"));

            ui.mod_warning_accepted = true;
            ui.mod_filter = crate::mods::ModBrowseFilter::OneClick;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_mods_grid_v94.ppm"));

            if std::env::var_os("LARP_UI_PREVIEW_LIVE_MODS").is_some() {
                if let Ok(live) = crate::mods::fetch_remote_mods("", crate::mods::ModBrowseFilter::All, 1, 6, &ui.mod_catalog) {
                    for m in live.iter().take(6) {
                        if !m.thumb_url.is_empty()
                            && let Some(img) = crate::thumbs::fetch_and_decode_thumb(&cfg.root_dir, &m.thumb_url, 320, 180)
                        {
                            ui.mod_thumbs.insert(m.thumb_url.clone(), img);
                        }
                    }
                    ui.mod_remote = live;
                    ui.mod_filter = crate::mods::ModBrowseFilter::All;
                    canvas.paint(&cfg, &hw, &ui);
                    canvas.write_ppm(&dir.join("launcher_mods_live_v94.ppm"));
                }
            }

            ui.tab = Tab::Credits;
            ui.selected = 0;
            ui.picker = None;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_credits_v71.ppm"));

            ui.tab = Tab::Mods;
            ui.selected = 0;
            ui.list_scroll = 0;
            ui.mod_warning_accepted = false;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_mods_warn_v94.ppm"));

            ui.mod_warning_accepted = true;
            ui.mod_filter = crate::mods::ModBrowseFilter::OneClick;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_mods_grid_v94.ppm"));

            if std::env::var_os("LARP_UI_PREVIEW_LIVE_MODS").is_some() {
                if let Ok(live) = crate::mods::fetch_remote_mods("", crate::mods::ModBrowseFilter::All, 1, 6, &ui.mod_catalog) {
                    for m in live.iter().take(6) {
                        if !m.thumb_url.is_empty()
                            && let Some(img) = crate::thumbs::fetch_and_decode_thumb(&cfg.root_dir, &m.thumb_url, 320, 180)
                        {
                            ui.mod_thumbs.insert(m.thumb_url.clone(), img);
                        }
                    }
                    ui.mod_remote = live;
                    ui.mod_filter = crate::mods::ModBrowseFilter::All;
                    canvas.paint(&cfg, &hw, &ui);
                    canvas.write_ppm(&dir.join("launcher_mods_live_v94.ppm"));
                }
            }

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

            ui.tab = Tab::Setup;
            ui.selected = 0;
            ui.setup_report = crate::setup::PcSetupReport::mock_clean();
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_setup_v71.ppm"));

            ui.tab = Tab::Builds;
            ui.selected = 0;
            ui.update_popup_open = true;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_update_modal_v71.ppm"));
            ui.update_popup_open = false;

            // Clean Idle-state previews (no pending-update badge) for Credits check & README showcase.
            let saved_update = std::mem::replace(&mut ui.update_state, crate::updater::UpdateState::Idle);
            ui.picker = None;
            ui.selected = 0;
            cfg.advanced_info = false;
            cfg.graphics_mode = crate::config::GraphicsMode::Custom;
            ui.tab = Tab::Play;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_readme_play_v94.ppm"));
            ui.tab = Tab::Graphics;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_readme_graphics_v94.ppm"));
            ui.tab = Tab::Credits;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_credits_v94.ppm"));
            cfg.graphics_mode = crate::config::GraphicsMode::SeriesX;
            ui.update_state = saved_update;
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
            device_id: 0,
            vram_mb: 16_191,
            shared_vram_mb: 0,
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

        // Verify PC Setup tab is strictly vendor-adaptive (zero NVIDIA strings on AMD) and renders 10 health checks.
        let amd_setup = rows_for_tab_full(
            Tab::Setup,
            &amd_cfg,
            &amd_hw,
            &crate::updater::UpdateState::Idle,
            HeapStatus::NotNvidia,
            &crate::setup::PcSetupReport::mock_clean(),
        );
        assert_eq!(amd_setup.len(), 10);
        for row in &amd_setup {
            assert!(!row.label.to_ascii_lowercase().contains("nvidia"), "AMD PC Setup leaked NVIDIA label: {}", row.label);
            assert!(!row.desc_body.to_ascii_lowercase().contains("nvidia"), "AMD PC Setup leaked NVIDIA desc: {}", row.desc_body);
        }

        let preset_meta = picker_meta(RowId::Console, &amd_cfg, &amd_hw).expect("preset picker");
        assert_eq!(preset_meta.options.len(), 5);
        assert_eq!(preset_meta.options[0].label, "Potato");
        assert_eq!(preset_meta.options[1].label, "Low (Series S)");
        assert_eq!(preset_meta.options[2].label, "Medium (Series X)");
        assert_eq!(preset_meta.options[3].label, "High");
        assert_eq!(preset_meta.options[4].label, "Ultra");

        let ctrl_meta = picker_meta(RowId::ControlsMode, &amd_cfg, &amd_hw).expect("controls picker");
        assert_eq!(ctrl_meta.options.len(), 2);
        assert!(ctrl_meta.options[0].label.contains("TrueKeys"));
    }

    #[test]
    fn right_card_pagefile_warning_is_system_managed_aware_and_clickable() {
        let hw34 = HardwareInfo {
            gpu_name: "NVIDIA GeForce RTX 4090".into(),
            vendor: GpuVendor::Nvidia,
            device_id: 0,
            vram_mb: 24_564,
            shared_vram_mb: 0,
            cpu_threads: 20,
            ram_gb: 32,
            commit_gb: 34,
            monitor_w: 2560,
            monitor_h: 1440,
        };
        let root = std::env::temp_dir().join(format!("hurricane_pf_ui_test_{}", std::process::id()));
        let cfg = LauncherConfig::load(root, &hw34);
        let mut ui = UiState::new(&cfg, &hw34);
        let mut canvas = Canvas::new(1280, 720).expect("canvas");

        // System-managed pagefile with >= 20 GB free OS disk: clean OK, no jump-to-fix hit rect.
        ui.setup_report = crate::setup::PcSetupReport::mock_clean();
        ui.setup_report.pagefile_system_managed = true;
        ui.setup_report.os_disk_free_gb = 40;
        let ok_hits = canvas.paint(&cfg, &hw34, &ui);
        assert_eq!(ui.setup_report.pagefile_level(&hw34), crate::setup::CheckLevel::Ok);
        assert!(!ok_hits.iter().any(|h| h.action == Action::JumpToSetupRow(RowId::SetupPagefile)));

        // Fixed/capped pagefile below 48 GB: clickable right-card warning + AUTO-FIX button in PC Setup.
        ui.setup_report.pagefile_system_managed = false;
        let fix_hits = canvas.paint(&cfg, &hw34, &ui);
        assert_eq!(ui.setup_report.pagefile_level(&hw34), crate::setup::CheckLevel::Fix);
        assert!(fix_hits.iter().any(|h| h.action == Action::JumpToSetupRow(RowId::SetupPagefile)));

        let setup_rows = rows_for_tab_full(
            Tab::Setup,
            &cfg,
            &hw34,
            &crate::updater::UpdateState::Idle,
            HeapStatus::Ok(2048),
            &ui.setup_report,
        );
        let pf_row = setup_rows.iter().find(|r| r.id == RowId::SetupPagefile).expect("SetupPagefile row");
        assert!(matches!(
            &pf_row.kind,
            RowKind::HealthCheck {
                status: crate::setup::CheckLevel::Fix,
                action: Some((btn, Action::FixPagefileAuto)),
                ..
            } if btn == "AUTO-FIX"
        ));
    }

    #[test]
    fn short_version_tag_strips_brand_prefix() {
        assert_eq!(short_version_tag("Hurricane-v91"), "v91");
        assert_eq!(short_version_tag("Hurricane-v91-test1"), "v91-test1");
        assert_eq!(short_version_tag("HURRICANE-V91"), "v91");
        assert_eq!(short_version_tag("dev"), "dev");
    }

    #[test]
    fn support_button_mods_manager_and_truekeys_restore_are_wired() {
        let hw = HardwareInfo {
            gpu_name: "AMD Radeon RX 9060 XT".into(),
            vendor: GpuVendor::Amd,
            device_id: 0,
            vram_mb: 16_384,
            shared_vram_mb: 0,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 64,
            monitor_w: 2560,
            monitor_h: 1440,
        };
        let root = std::env::temp_dir().join(format!("hurricane_mods_ui_test_{}", std::process::id()));
        let mut cfg = LauncherConfig::load(root, &hw);
        cfg.mods.push(ModEntry {
            name: "Kerosene.asi".into(),
            path: PathBuf::from("mods/Kerosene.asi"),
            enabled: true,
            required_deps: vec!["vicehook".into()],
            missing_deps: vec!["vicehook".into()],
            version: Some("v0.13.1-alpha".into()),
        });
        let mut ui = UiState::new(&cfg, &hw);
        ui.tab = Tab::Mods;
        let mut canvas = Canvas::new(BASE_W, BASE_H).expect("canvas");

        // Opening Mod Browser before acknowledgement must present the required safety & clean-log modal.
        let warn_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(warn_hits.iter().any(|h| h.action == Action::OpenSupport), "sidebar Fluxer Support button missing");
        assert!(warn_hits.iter().any(|h| h.action == Action::AcceptModWarning), "Mod Safety Accept button missing");
        assert!(warn_hits.iter().any(|h| h.action == Action::DeclineModWarning), "Mod Safety Back button missing");

        // Once accepted, Mod Browser exposes local install, Fix Deps, Disable All Mods, and 1-click catalog cards.
        ui.mod_warning_accepted = true;
        let hits = canvas.paint(&cfg, &hw, &ui);
        assert!(hits.iter().any(|h| h.action == Action::OpenSupport), "sidebar Fluxer Support button missing");
        assert!(hits.iter().any(|h| h.action == Action::InstallModFile), "INSTALL .ZIP/.ASI button missing");
        assert!(hits.iter().any(|h| h.action == Action::FixMissingModDeps), "FIX DEPS button missing");
        assert!(hits.iter().any(|h| h.action == Action::DisableAllMods), "DISABLE ALL MODS button missing");
        assert!(hits.iter().any(|h| h.action == Action::InstallCatalogMod(0)), "1-click catalog INSTALL button missing");

        ui.mod_filter = crate::mods::ModBrowseFilter::Installed;
        let inst_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(inst_hits.iter().any(|h| h.action == Action::ToggleInstalledMod(0)), "installed mod toggle missing");
        assert!(inst_hits.iter().any(|h| h.action == Action::UninstallMod(0)), "installed mod REMOVE missing");

        // Series S / Series X / Custom -> Potato..Ultra graphics selector
        ui.tab = Tab::Graphics;
        cfg.graphics_mode = GraphicsMode::SeriesX;
        let gfx_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(gfx_hits.iter().any(|h| h.action == Action::SetGraphicsMode(GraphicsMode::SeriesS)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::SetGraphicsMode(GraphicsMode::SeriesX)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::SetGraphicsMode(GraphicsMode::Custom)));
        assert!(!gfx_hits.iter().any(|h| matches!(h.action, Action::SetCustomTier(_))));

        cfg.graphics_mode = GraphicsMode::Custom;
        let custom_hits = canvas.paint(&cfg, &hw, &ui);
        for preset in GraphicsPreset::SELECTABLE {
            assert!(
                custom_hits.iter().any(|h| h.action == Action::SetCustomTier(preset)),
                "missing custom tier button for {preset:?}"
            );
        }

        ui.tab = Tab::Setup;
        ui.setup_report = crate::setup::PcSetupReport::mock_clean();
        ui.setup_report.truekeys_bundled_ok = false;
        ui.setup_report.truekeys_external_ok = false;
        let setup_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(setup_hits.iter().any(|h| h.action == Action::RestoreTrueKeys), "TrueKeys RESTORE button missing");

        ui.tab = Tab::Credits;
        let cred_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(cred_hits.iter().filter(|h| h.action == Action::OpenSupport).count() >= 2, "sidebar + credits Fluxer links");

        // Every PC Setup row (including missing-shader FIX rows without an auto-fix) must open the guide modal,
        // and the Reset Shader Cache header button + modal actions must be wired.
        ui.tab = Tab::Setup;
        ui.setup_report = crate::setup::PcSetupReport::mock_clean();
        ui.setup_report.shader_dxil_count = 0;
        let s_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(s_hits.iter().any(|h| h.action == Action::OpenSetupGuide(RowId::SetupShaders)));
        assert!(s_hits.iter().any(|h| h.action == Action::OpenShaderCacheModal));

        ui.setup_guide = Some(SetupGuideState {
            row_id: RowId::SetupShaders,
            error_note: Some("Sample failure".into()),
        });
        let g_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(g_hits.iter().any(|h| h.action == Action::CloseSetupGuide));
        assert!(g_hits.iter().any(|h| h.action == Action::OpenReleasePage));
        ui.setup_guide = None;

        ui.shader_cache_modal_open = true;
        let c_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(c_hits.iter().any(|h| h.action == Action::ClearShaderCache));
        assert!(c_hits.iter().any(|h| h.action == Action::ClearGameAndDriverCache));
        assert!(c_hits.iter().any(|h| h.action == Action::CloseShaderCacheModal));
    }
}
