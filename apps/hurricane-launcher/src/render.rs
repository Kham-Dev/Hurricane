//! Hurricane Studio Obsidian-Plum desktop renderer for `Hurricane.exe`.
//! Double-buffered 32-bit GDI DIB section with exact `GetTextMetricsW`
//! cap-height centering, strict zero-overlap column width budgeting,
//! anti-aliased rounded studio cards/pills, and native scrollable pop-out pickers.

use std::collections::HashMap;
use std::ffi::c_void;

use crate::config::{BUILD_TAG, GraphicsMode, GraphicsPreset, LauncherConfig};
use crate::hw::{HardwareInfo, HeapStatus, ProfileChoice};

#[path = "render_v2.rs"]
mod v2;
pub use v2::{SettingsSubTab, SystemSubTab, recommended_preset_for_hw};

pub const BASE_W: u32 = 1180;
pub const BASE_H: u32 = 720;

/// Maximum rows visible inside an open pop-out picker viewport at once.
pub const PICKER_VISIBLE_ROWS: usize = 9;

pub type Rgb = (u8, u8, u8);

// Hurricane Boosted Classic Obsidian-Plum & Neon Vice-Rose palette (matched 1:1 with F9 & F10).
const BAR_TOP: Rgb = (0x13, 0x0A, 0x20);
const BAR_BOT: Rgb = (0x0E, 0x08, 0x18);
const RAIL_BG: Rgb = (0x10, 0x08, 0x1B);
const FOOT_BG: Rgb = (0x0B, 0x06, 0x12);

const CARD_TOP: Rgb = (0x12, 0x0A, 0x1E);
const CARD_BOT: Rgb = (0x12, 0x0A, 0x1E);
const ELEV_BG: Rgb = (0x1A, 0x0F, 0x2C);
const RECESS_BG: Rgb = (0x0C, 0x07, 0x14);
const BORDER_SUBTLE: Rgb = (0x2B, 0x1B, 0x42);
const BORDER_HOVER: Rgb = (0x56, 0x34, 0x78);
const TRACK_BG: Rgb = (0x24, 0x15, 0x38);
const PILL_BG: Rgb = (0x26, 0x14, 0x3B);
const TAB_ACTIVE: Rgb = (0x2B, 0x16, 0x44);

const FLUXER_L: Rgb = (0x24, 0x11, 0x35);
const FLUXER_R: Rgb = (0x18, 0x0D, 0x27);
const FLUXER_RIM: Rgb = (0x5E, 0x2F, 0x7A);

const MODAL_BG: Rgb = (0x12, 0x0A, 0x1E);
const MODAL_FOOT: Rgb = (0x0E, 0x08, 0x18);
const CALLOUT_BG: Rgb = (0x16, 0x0D, 0x24);

const ROW_SEL_L: Rgb = (0x3A, 0x15, 0x36);
const ROW_SEL_R: Rgb = (0x1E, 0x11, 0x30);
const ROW_HOV: Rgb = (0x1D, 0x12, 0x2E);
const SWITCH_OFF: Rgb = TRACK_BG;
const SELECT_INK: Rgb = (0x12, 0x05, 0x14);

const WHITE: Rgb = (0xFF, 0xFF, 0xFF);
const BODY_TEXT: Rgb = (0xE8, 0xDF, 0xF2);
const LILAC: Rgb = (0xB8, 0xA6, 0xCC);
const DIM: Rgb = (0x83, 0x6F, 0x9C);
const PINK: Rgb = (0xFF, 0x4D, 0x8D);
const PINK_HOVER: Rgb = (0xFF, 0x79, 0xB0);
const PEACH: Rgb = (0xFF, 0x9F, 0x68);
const PEACH_HI: Rgb = (0xFF, 0xB8, 0x8C);
const PINK_LIGHT: Rgb = (0xFF, 0x79, 0xB0);
const MINT: Rgb = (0x34, 0xD3, 0x99);
const MINT_HI: Rgb = (0x6E, 0xE7, 0xB7);
const MINT_BG: Rgb = (0x12, 0x2A, 0x27);
const AMBER: Rgb = (0xFF, 0xB4, 0x54);
const AMBER_BG: Rgb = (0x28, 0x1E, 0x14);
const WARN_RED: Rgb = (0xFF, 0x5C, 0x7C);
const WARN_BG: Rgb = (0x2E, 0x14, 0x22);
const NEUTRAL_BG: Rgb = (0x1A, 0x0F, 0x2C);

const HEAD_FACE: &str = "Bahnschrift SemiBold Condensed";
const BODY_FACE: &str = "Segoe UI";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Play = 0,
    Settings = 1,
    Shaders = 2,
    Saves = 3,
    Mods = 4,
    System = 5,
}

impl Tab {
    pub const TOP_NAV: [Tab; 6] = [
        Tab::Play,
        Tab::Settings,
        Tab::Shaders,
        Tab::Saves,
        Tab::Mods,
        Tab::System,
    ];
    pub const ALL: [Tab; 6] = Self::TOP_NAV;

    pub fn visible_tabs(_advanced: bool) -> &'static [Tab] {
        &Self::TOP_NAV
    }

    pub fn label(self) -> &'static str {
        match self {
            Tab::Play => "Play",
            Tab::Settings => "Settings",
            Tab::Shaders => "Shaders",
            Tab::Saves => "Saves",
            Tab::Mods => "Mods",
            Tab::System => "System",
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
    FixRtssExclude,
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
    // HURRICANE | VICE unified redesign actions
    SetEngineMode(crate::config::EngineMode),
    ResetRecommendedPreset,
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
    ToggleViseLoader,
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
    // Hurricane Launcher v2 navigation, inline controls & offline Shader Pre-Loader
    SelectSubTab(SettingsSubTab),
    SelectSystemSubTab(SystemSubTab),
    FocusSettingsSearch,
    ClearSettingsSearch,
    ToggleModifiedFilter,
    ResetSection,
    ResetSingleSetting(RowId),
    TogglePlayMenu,
    InspectSetting(RowId),
    SetInlineChoice(RowId, usize),
    ToggleSetting(RowId),
    SelectPrepareMode(crate::shaders::PrepareModeChoice),
    StartShaderPrep,
    PauseShaderPrep,
    VerifySettingsXml,
    OpenSavesFolder,
    OpenBindingsIni,
    RunAutoRepair,
    RestoreBackupIndex(usize),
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

    pub fn inspect_id(&self) -> Option<RowId> {
        match self.action {
            Action::InspectSetting(id)
            | Action::SetInlineChoice(id, _)
            | Action::CycleSetting(id, _)
            | Action::ToggleSetting(id)
            | Action::ResetSingleSetting(id)
            | Action::OpenPicker(id, _) => Some(id),
            Action::BrowseGameDir => Some(RowId::GameDir),
            _ => None,
        }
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
    EngineMode,
    GameDir,
    Console,
    ControlsMode,
    PerfOverlay,
    CaptureMode,
    IndependentFlip,
    AdvancedInfo,
    // Graphics (clean essential rows)
    Resolution,
    UltrawideVirtualHud,
    DisplayMode,
    FrameRate,
    Upscaler,
    UpscalerMode,
    DlssPreset,
    UpscalerSharpening,
    TextureDetail,
    FrameGeneration,
    FrameGenerator,
    NvidiaReflex,
    AdaptiveVrs,
    FullReflections,
    ShadowSmoothing,
    FastSimulation,
    TreeLodScale,
    RtUltra,
    UltraGi,
    RtFarObjects,
    AmdAntiLag2,
    SharpShadows,
    RamTrim,
    SunShadowDistance,
    SharperTextures,
    DepthOfField,
    MotionBlur,
    RainFix,
    WeatherMode,
    WeatherVariance,
    Hdr,
    HudPlacement,
    HudScale,
    Exposure,
    // Controls & Game (v2 single-source-of-truth rows)
    AimSensitivity,
    InvertY,
    VehicleAutoCenter,
    PromptIcons,
    ScopePrecision,
    KbmEnabled,
    ConsoleTarget,
    PedDensity,
    VehicleDensity,
    FirstPerson,
    Language,
    KeptMips,
    FeedDirect,
    KeepGraphicsPipelines,
    // Advanced (only shown when Advanced Settings = On)
    HardwareProfile,
    PreloadThreads,
    ReflexSleep,
    AntiLag2,
    MfgUnlocker,
    RayReconstruction,
    FrameWarp,
    AudioBuffer,
    AudioForceStereo,
    AudioStereoDownmix,
    DiscordRpc,
    FgDrivingPause,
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
    // Mods
    ModItem(usize),
    CatalogMod(usize),
    EmptyMods,
    // PC Setup
    SetupDriver,
    SetupPagefile,
    SetupVendorRuntime,
    SetupHags,
    SetupGameFiles,
    SetupShaders,
    SetupRemappers,
    SetupRtss,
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
    pub sub_tab: SettingsSubTab,
    pub system_sub_tab: SystemSubTab,
    pub play_menu_open: bool,
    pub settings_search: String,
    pub settings_search_focused: bool,
    pub filter_modified_only: bool,
    pub hover_inspect: Option<RowId>,
    pub selected_inspect: Option<RowId>,
    pub shader_prep: crate::shaders::ShaderPrepState,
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
        let mut shader_prep = crate::shaders::ShaderPrepState::default();
        #[cfg(not(test))]
        crate::shaders::probe_shader_cache(cfg, &mut shader_prep);
        #[cfg(test)]
        {
            shader_prep.cached_estimate = 96_022;
            shader_prep.has_pipelines_cache = true;
            shader_prep.phase_text = "Cache synced with current settings & 96 shader replacements (~96,022 cached)".to_owned();
        }
        Self {
            tab: Tab::Play,
            sub_tab: SettingsSubTab::Graphics,
            system_sub_tab: SystemSubTab::Health,
            play_menu_open: false,
            settings_search: String::new(),
            settings_search_focused: false,
            filter_modified_only: false,
            hover_inspect: None,
            selected_inspect: None,
            shader_prep,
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
        rtss_running: false,
        rtss_profiles_dir: None,
        rtss_excluded: false,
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
    _update_state: &crate::updater::UpdateState,
    heap_status: HeapStatus,
    setup: &crate::setup::PcSetupReport,
    _mod_catalog: &[crate::mods::CatalogMod],
    _mod_busy: Option<&str>,
) -> Vec<UiRow> {
    match tab {
        Tab::System => build_setup_rows(cfg, hw, heap_status, setup),
        Tab::Play | Tab::Settings | Tab::Shaders | Tab::Saves | Tab::Mods => Vec::new(),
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
    } else if setup.shader_heap_count > 0 {
        format!("Clean ({} DXIL · {} heap)", setup.shader_dxil_count, setup.shader_heap_count)
    } else {
        format!("Clean ({} DXIL)", setup.shader_dxil_count)
    };

    let rem_lvl = setup.remappers_level();
    let rem_val = if setup.remappers.is_empty() {
        "None running".into()
    } else {
        setup.remappers.join(", ")
    };

    let rtss_lvl = setup.rtss_level();
    let rtss_val = if setup.rtss_running && !setup.rtss_excluded {
        "Running (hooking active)".into()
    } else if setup.rtss_excluded {
        "Excluded (safe)".into()
    } else {
        "Not running".into()
    };
    let rtss_act = if setup.rtss_running && !setup.rtss_excluded {
        Some(("EXCLUDE".into(), Action::FixRtssExclude))
    } else {
        None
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
                if setup.shader_heap_count > 0 {
                    format!(
                        "Clean Hurricane replacement set ({} DXIL shaders, {} large-heap variants, decal interface {}). No stale defines or foreign shader packs detected.",
                        setup.shader_dxil_count,
                        setup.shader_heap_count,
                        if setup.shader_has_decal_interface { "present" } else { "optional" }
                    )
                } else {
                    format!(
                        "Clean Hurricane replacement set ({} DXIL shaders). No stale defines or foreign shader packs detected.",
                        setup.shader_dxil_count
                    )
                }
            } else if setup.shader_defines_nonempty {
                "A non-empty bin\\shader-replace\\shader-replace.defines file was found (usually left over from a foreign shader pack) and can break Hurricane's shader replacements. Click CLEAN to remove it right now.".into()
            } else if !setup.shader_foreign_dirs.is_empty() {
                format!("Unexpected folder(s) inside bin\\shader-replace\\: {}. Foreign shader packs can cause visual glitches or crashes.", setup.shader_foreign_dirs.join(", "))
            } else {
                "bin\\shader-replace\\ is missing or empty. Re-extract the Hurricane update ZIP so all replacement shaders match your build.".into()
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
            id: RowId::SetupRtss,
            label: "RivaTuner (RTSS)".into(),
            desc_title: "RIVATUNER / MSI AFTERBURNER OVERLAY CHECK".into(),
            desc_body: if setup.rtss_running && !setup.rtss_excluded {
                "RivaTuner Statistics Server is running and hooking DXGI Present, which conflicts with FSR/DLSS Frame Generation and causes frame-pacing spikes. Click EXCLUDE to add an automatic RTSS exception for larp-hurricane.exe (MSI Afterburner stays running, only the hook on Hurricane turns off).".into()
            } else if setup.rtss_excluded {
                "Hurricane is excluded in RivaTuner Statistics Server (EnableHooking=0) — no RTSS overlay hook conflicts with Frame Generation.".into()
            } else {
                "RivaTuner Statistics Server is not running. Use Hurricane's built-in F9 FPS counter instead — zero overlay hook overhead.".into()
            },
            impact: impact_for(rtss_lvl, "NO RTSS HOOK CONFLICT", "CLICK EXCLUDE TO STOP FG STUTTER", "EXCLUDE IN RTSS"),
            kind: RowKind::HealthCheck {
                status: rtss_lvl,
                badge: rtss_lvl.badge().into(),
                value: rtss_val,
                action: rtss_act,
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
                            "Series S stock lighting & full textures · 0.5× distance · 50% traffic · 256×128 water reflections",
                            None,
                        ),
                        GraphicsPreset::Low => (
                            "Authentic Xbox Series S baseline · untouched lighting, skin, level-4 water & volumetrics",
                            Some("SERIES S".to_owned()),
                        ),
                        GraphicsPreset::Medium => (
                            "Authentic Xbox Series X baseline · balanced shadows, level-4 water & volumetrics (default)",
                            Some("SERIES X".to_owned()),
                        ),
                        GraphicsPreset::High => (
                            "Series X + High GI/lighting/shadows · 1024×512 water · 1.5× draw & grass · 125% traffic",
                            None,
                        ),
                        GraphicsPreset::Ultra => (
                            "Series X + Ultra BVH & character/vehicle textures · VRS off · safe reflections & level-4 water/volumetrics",
                            Some("ULTRA".to_owned()),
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
            let cur = usize::from(cfg.truekeys_enabled);
            Some(PickerMeta {
                title: "PC CONTROLS MODE".into(),
                subtitle: "Choose Hurricane's Built-in Native PC Controls or optional TrueKeys plugin".into(),
                confirm_label: None,
                options: vec![
                    opt(
                        "Built-in Native PC".into(),
                        Some("Integrated 1:1 mouse aim, native vehicle/flight controls, PC key icons & live F10 Key Bindings".into()),
                        Some("RECOMMENDED".into()),
                        true,
                        cur == 0,
                    ),
                    opt(
                        "TrueKeys Plugin (Optional)".into(),
                        Some("External TrueKeys DLL injection (rebind live via bin\\truekeys\\truekeys.ini)".into()),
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
        RowId::EngineMode => {
            let cur = match cfg.engine_mode {
                crate::config::EngineMode::Auto => 0,
                crate::config::EngineMode::NativeDx12 => 1,
                crate::config::EngineMode::Classic => 2,
            };
            let (_, fallback_reason) = cfg.resolved_engine(hw);
            let sub = fallback_reason.unwrap_or_else(|| {
                "Auto enables Native DX12 on every GPU passing the DX12 12.1 + DXR 1.1 + Mesh + ReBAR check, and locks unsupported GPUs to Classic Core".into()
            });
            let auto_desc = "Native DX12 on supported NVIDIA & AMD GPUs · Classic fallback for unsupported GPUs";
            let native_desc = "Direct PC D3D12 shader renderer — highest FPS & smoothest frame pacing (requires DX12 12.1, DXR 1.1, Mesh Shaders & ReBAR)";
            Some(PickerMeta {
                title: "HURRICANE ENGINE CORE".into(),
                subtitle: sub,
                confirm_label: None,
                options: vec![
                    opt("Auto (Recommended)".into(), Some(auto_desc.into()), Some("RECOMMENDED".into()), true, cur == 0),
                    opt("Native DX12 Core".into(), Some(native_desc.into()), Some("DX12".into()), false, cur == 1),
                    opt("Classic Core".into(), Some("Legacy Classic renderer — fallback for older or non-ReBAR GPUs".into()), None, false, cur == 2),
                ],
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
                ("default", "Unlimited", "Uncapped PC frame rate · starts uncapped by default", true),
                ("240", "240 FPS", "Display cap (120 base w/ 2x · 60 base w/ 4x)", false),
                ("165", "165 FPS", "Display cap for 165 Hz monitors (83 base w/ 2x)", false),
                ("144", "144 FPS", "Display cap for 144 Hz monitors (72 base w/ 2x)", false),
                ("120", "120 FPS", "Display cap (60 base w/ 2x · 40 w/ 3x · 30 w/ 4x)", false),
                ("90", "90 FPS", "Display cap (45 base w/ 2x · 30 base w/ 3x)", false),
                ("60", "60 FPS", "Display cap (30 base w/ 2x FG)", false),
                ("40", "40 FPS", "40 FPS native · clamps to 60 (30 base) if FG is on", false),
                ("30", "30 FPS", "30 FPS native · console lock (60 display w/ 2x FG)", false),
            ];
            let cur = vals.iter().position(|(k, _, _, _)| *k == cfg.frame_rate).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, rec))| opt((*lbl).into(), Some((*sub).into()), rec.then(|| "DEFAULT".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "FPS CAP (FG-AWARE)".into(),
                subtitle: if hw.vendor == crate::hw::GpuVendor::Nvidia {
                    "Optional display FPS cap · paces cleanly with DLSS / FSR / XeSS Frame Gen"
                } else {
                    "Optional display FPS cap · paces cleanly with FSR / XeSS Frame Gen"
                }
                .into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::Upscaler => {
            let is_intel = hw.vendor == crate::hw::GpuVendor::Intel;
            let vals: Vec<(&str, &str, &str, bool)> = if is_nvidia {
                vec![
                    ("dlss", "NVIDIA DLSS", "RTX AI upscaling — sharpest picture & cooler GPU", true),
                    ("fsr", "AMD FSR (4 / 3.1)", "Cross-vendor upscaling fallback", false),
                    ("xess", "Intel XeSS", "Intel XeSS 2.0 cross-vendor upscaling", false),
                    ("off", "Off (Title Scaler)", "Stock console scaler — higher GPU load", false),
                ]
            } else {
                vec![
                    ("fsr", "AMD FSR (4 / 3.1)", "Auto FSR 4 on RDNA 4 · FSR 3.1 on older GPUs", !is_intel),
                    ("xess", "Intel XeSS", "Intel XeSS 2.0 upscaling (native on Intel Arc)", is_intel),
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
        RowId::DlssPreset => {
            let vals: [(&str, &str, &str, bool); 6] = [
                ("auto", "Auto (Preset E CNN)", "Fast CNN model — highest FPS & zero transformer overhead", true),
                ("e", "Preset E (CNN)", "Explicit DLSS 3.7+ CNN model — sharpest perf/quality balance", false),
                ("j", "Preset J (Transformer)", "DLSS 4 Transformer model — richer fine detail, heavier GPU cost", false),
                ("k", "Preset K (Transformer)", "DLSS 4 Transformer tuned for cleaner thin edges & foliage", false),
                ("l", "Preset L (Transformer)", "DLSS 4.5 Transformer tuned for Ultra Performance / lower render scale", false),
                ("m", "Preset M (Transformer)", "DLSS 4.5 Transformer tuned for Performance & Balanced modes", false),
            ];
            let cur = vals.iter().position(|(k, _, _, _)| k.eq_ignore_ascii_case(&cfg.dlss_preset)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, rec))| {
                    opt((*lbl).into(), Some((*sub).into()), rec.then(|| "RECOMMENDED".into()), true, i == cur)
                })
                .collect();
            Some(PickerMeta {
                title: "DLSS MODEL PRESET".into(),
                subtitle: "Switches DLSS Super Resolution neural network live in F10".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::FrameGeneration => {
            let allows_multi = matches!(cfg.frame_generator.as_str(), "mvfg" | "auto" | "fsr");
            let vals: Vec<(&str, &str, &str, bool)> = if is_nvidia {
                vec![
                    ("2x", "2X Frame Generation", "Doubles visual smoothness (best balance)", true),
                    ("3x", "3X Multi-Frame Gen", "3X smoothness · RTX 40/50 (FSR switches to MVFG)", false),
                    ("4x", "4X Multi-Frame Gen", "4X smoothness · higher GPU load & latency (RTX 40/50)", false),
                    ("5x", "5X Multi-Frame Gen", "5X smoothness · very high GPU load & latency (RTX 40/50)", false),
                    ("6x", "6X Multi-Frame Gen", "Max 6X smoothness · highest GPU load & latency (RTX 40/50)", false),
                    ("off", "Off", "Native frames only · lowest latency", false),
                ]
            } else if allows_multi {
                let multi_sub = if cfg.frame_generator == "mvfg" {
                    "Hurricane MVFG (any GPU)"
                } else {
                    "auto-switches to MVFG (FSR is 2X-max)"
                };
                vec![
                    ("2x", "2X Frame Generation", "Doubles visual smoothness (FSR 3.1 · MVFG when selected)", true),
                    ("3x", "3X Multi-Frame Gen", multi_sub, false),
                    ("4x", "4X Multi-Frame Gen", multi_sub, false),
                    ("5x", "5X Multi-Frame Gen", multi_sub, false),
                    ("6x", "6X Multi-Frame Gen", multi_sub, false),
                    ("off", "Off", "Native frames only · lowest latency", false),
                ]
            } else {
                vec![
                    ("2x", "2X Frame Generation", "Doubles visual smoothness (XeSS caps at 2X on non-Intel)", true),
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
        RowId::FrameGenerator => {
            let is_intel = hw.vendor == crate::hw::GpuVendor::Intel;
            let vals: Vec<(&str, &str, &str, Option<&str>)> = if is_nvidia {
                vec![
                    ("auto", "Auto (DLSS)", "Uses NVIDIA DLSS FG when available (2X–6X)", None),
                    ("dlss", "NVIDIA DLSS", "Native RTX DLSS Frame Generation (Streamline)", Some("RECOMMENDED")),
                    ("fsr", "AMD FSR 3.1", "Cross-vendor AMD FSR Frame Gen (2X)", None),
                    ("xess", "Intel XeSS", "Intel XeSS Frame Gen (2X · uses Intel XeLL)", None),
                    ("mvfg", "Hurricane MVFG (2X–6X)", "Built-in motion-vector FG · no external DLLs (2X–6X)", None),
                ]
            } else {
                vec![
                    ("auto", "Auto (FSR 2X / MVFG 3X–6X)", "FSR 3.1 at 2X · automatically uses MVFG for 3X–6X", None),
                    ("fsr", "AMD FSR 3.1", "Native AMD Frame Gen (2X · recommended for Radeon)", (!is_intel).then_some("RECOMMENDED")),
                    ("xess", "Intel XeSS", "Intel XeSS Frame Gen (2X · native on Intel Arc)", is_intel.then_some("RECOMMENDED")),
                    ("mvfg", "Hurricane MVFG (2X–6X)", "Built-in motion-vector FG · no external DLLs (2X–6X)", None),
                ]
            };
            let cur = vals.iter().position(|(k, _, _, _)| k.eq_ignore_ascii_case(&cfg.frame_generator)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub, badge))| {
                    opt((*lbl).into(), Some((*sub).into()), badge.map(str::to_owned), true, i == cur)
                })
                .collect();
            Some(PickerMeta {
                title: "FRAME GENERATOR".into(),
                subtitle: "Choose the Frame Generation engine — Auto uses FSR at 2X and MVFG at 3X–6X".into(),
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
        RowId::TreeLodScale => {
            let vals = [
                ("1x", "1x (Default)", "Keep the game's original tree model distances"),
                ("2x", "2x", "Double 3D tree distance before billboards (light GPU cost)"),
                ("3x", "3x", "3x 3D tree distance (up to 500 m)"),
                ("4x", "4x", "4x 3D tree distance (up to 500 m)"),
                ("5x", "5x", "5x 3D tree distance (up to 500 m)"),
                ("6x", "6x", "6x 3D tree distance (up to 500 m)"),
                ("7x", "7x", "7x 3D tree distance (up to 500 m)"),
                ("8x", "8x", "8x 3D tree distance (up to 500 m)"),
                ("9x", "9x", "9x 3D tree distance (up to 500 m)"),
                ("10x", "10x (Max)", "Maximum 3D tree distance (up to 500 m; heaviest GPU cost)"),
            ];
            let cur = vals
                .iter()
                .position(|(k, _, _)| k.eq_ignore_ascii_case(&cfg.tree_lod_scale))
                .unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub))| opt((*lbl).into(), Some((*sub).into()), (i == 0).then(|| "DEFAULT".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "TREE LOD DISTANCE".into(),
                subtitle: "Keep full 3D tree models farther out before flat billboards (next launch)".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::RtUltra => {
            let vals = [
                ("off", "Off (Default)", "Game default RT reflection resolution and rays"),
                ("crisp", "Crisp", "Sharper high-detail RT reflections (live in F10)"),
                ("max", "Max", "Full-resolution multi-ray RT reflections (heaviest GPU cost)"),
            ];
            let cur = vals.iter().position(|(k, _, _)| k.eq_ignore_ascii_case(&cfg.rt_ultra)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub))| opt((*lbl).into(), Some((*sub).into()), (i == 0).then(|| "DEFAULT".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "ULTRA RT REFLECTIONS".into(),
                subtitle: "Upgrade ray-traced reflection resolution and rays in Native DX12 (switches live)".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::SunShadowDistance => {
            let vals = [
                ("1x", "1x (Default)", "Keep the game's original sun shadow cascade distance"),
                ("1.5x", "1.5x", "50% farther crisp sun shadow cascades (light GPU cost)"),
                ("2x", "2x", "Double sun shadow cascade distance"),
                ("2.5x", "2.5x", "2.5x sun shadow cascade distance"),
                ("3x", "3x (Max)", "Triple sun shadow cascade distance (heaviest shadow cost)"),
            ];
            let cur = vals.iter().position(|(k, _, _)| k.eq_ignore_ascii_case(&cfg.sun_shadow_distance)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub))| opt((*lbl).into(), Some((*sub).into()), (i == 0).then(|| "DEFAULT".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "SUN SHADOW DISTANCE".into(),
                subtitle: "Extend sun shadow cascade reach in Native DX12 without clipping outer bounds (switches live)".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::UpscalerSharpening => {
            let vals = [
                ("off", "Off", "No post-upscale sharpening"),
                ("0.1", "0.1 (Subtle)", "Very light RCAS / CAS / NIS sharpening"),
                ("0.2", "0.2 (Default)", "Balanced crispness (default for FSR RCAS & Classic)"),
                ("0.3", "0.3", "Light-medium sharpening"),
                ("0.5", "0.5 (Medium)", "Noticeable edge sharpening"),
                ("0.7", "0.7 (Strong)", "Strong sharpening"),
                ("1", "1.0 (Max)", "Maximum sharpening pass"),
            ];
            let cur = vals.iter().position(|(k, _, _)| k.eq_ignore_ascii_case(&cfg.upscaler_sharpening)).unwrap_or(2);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub))| opt((*lbl).into(), Some((*sub).into()), (i == 2).then(|| "DEFAULT".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "UPSCALER SHARPENING".into(),
                subtitle: "FSR RCAS / CAS / NIS post-upscale sharpening (live in F10)".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::AimSensitivity => {
            let vals = [
                ("0.0008", "Very Low (0.0008)", "Slow, high-precision mouse look"),
                ("0.0010", "Low (0.0010)", "Steady aim for high-DPI mice"),
                ("0.0012", "Medium-Low (0.0012)", "Slightly slower than stock"),
                ("0.0015", "Default (0.0015)", "Balanced built-in Native PC look speed"),
                ("0.0018", "Medium-High (0.0018)", "Faster camera rotation"),
                ("0.0022", "High (0.0022)", "Quick 180-degree turns"),
                ("0.0028", "Very High (0.0028)", "Fastest sensitivity (low-DPI mice)"),
            ];
            let cur = vals.iter().position(|(k, _, _)| k.eq_ignore_ascii_case(&cfg.aim_sensitivity)).unwrap_or(3);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (_, lbl, sub))| opt((*lbl).into(), Some((*sub).into()), (i == 3).then(|| "DEFAULT".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "MOUSE LOOK SENSITIVITY (BINDINGS.INI)".into(),
                subtitle: "Adjusts AimSensitivity directly in bindings.ini (or press [ / ] live in-game)".into(),
                confirm_label: None,
                options,
                current: cur,
            })
        }
        RowId::Language => {
            let vals = [
                ("en", "English"),
                ("de", "Deutsch"),
                ("fr", "Français"),
                ("es", "Español"),
                ("pl", "Polski"),
                ("pt-BR", "Português (BR)"),
                ("tr", "Türkçe"),
                ("ru", "Русский"),
                ("zh-CN", "简体中文"),
                ("zh-TW", "繁體中文"),
            ];
            let cur = vals.iter().position(|(k, _)| k.eq_ignore_ascii_case(&cfg.language)).unwrap_or(0);
            let options = vals
                .iter()
                .enumerate()
                .map(|(i, (code, lbl))| opt((*lbl).into(), Some(format!("locales\\{code}.json")), (i == 0).then(|| "DEFAULT".into()), true, i == cur))
                .collect();
            Some(PickerMeta {
                title: "OVERLAY & MENU LANGUAGE".into(),
                subtitle: "Display language for F10 menu, F9 performance HUD, and advisor".into(),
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
            cfg.truekeys_enabled = idx == 1;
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
        RowId::EngineMode => {
            cfg.engine_mode = match idx {
                1 => crate::config::EngineMode::NativeDx12,
                2 => crate::config::EngineMode::Classic,
                _ => crate::config::EngineMode::Auto,
            };
        }
        RowId::DisplayMode => {
            cfg.display_mode = if idx == 1 { "windowed" } else { "borderless" }.to_owned();
        }
        RowId::FrameRate => {
            if let Some(&v) = ["default", "240", "165", "144", "120", "90", "60", "40", "30"].get(idx) {
                cfg.frame_rate = v.to_owned();
            }
        }
        RowId::Upscaler => {
            let list: &[&str] = if is_nvidia { &["dlss", "fsr", "xess", "off"] } else { &["fsr", "xess", "off"] };
            if let Some(&v) = list.get(idx) {
                cfg.upscaler = v.to_owned();
            }
        }
        RowId::UpscalerMode => {
            if let Some(&v) = ["native", "ultra quality", "quality", "balanced", "performance", "ultra performance"].get(idx) {
                cfg.upscaler_mode = v.to_owned();
            }
        }
        RowId::DlssPreset => {
            if let Some(&v) = ["auto", "e", "j", "k", "l", "m"].get(idx) {
                cfg.dlss_preset = v.to_owned();
            }
        }
        RowId::FrameGeneration => {
            let list: &[&str] = if is_nvidia || matches!(cfg.frame_generator.as_str(), "mvfg" | "auto" | "fsr") {
                &["2x", "3x", "4x", "5x", "6x", "off"]
            } else {
                &["2x", "off"]
            };
            if let Some(&v) = list.get(idx) {
                cfg.frame_generation = v.to_owned();
            }
        }
        RowId::FrameGenerator => {
            let list: &[&str] = if is_nvidia {
                &["auto", "dlss", "fsr", "xess", "mvfg"]
            } else {
                &["auto", "fsr", "xess", "mvfg"]
            };
            if let Some(&v) = list.get(idx) {
                cfg.frame_generator = v.to_owned();
                if !matches!(cfg.frame_generator.as_str(), "mvfg" | "auto" | "fsr")
                    && !is_nvidia
                    && !matches!(cfg.frame_generation.as_str(), "off" | "2x")
                {
                    cfg.frame_generation = "2x".to_owned();
                }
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
        RowId::UpscalerSharpening => {
            if let Some(&v) = ["off", "0.1", "0.2", "0.3", "0.5", "0.7", "1"].get(idx) {
                cfg.upscaler_sharpening = v.to_owned();
            }
        }
        RowId::TreeLodScale => {
            if let Some(&v) = ["1x", "2x", "3x", "4x", "5x", "6x", "7x", "8x", "9x", "10x"].get(idx) {
                cfg.tree_lod_scale = v.to_owned();
            }
        }
        RowId::RtUltra => {
            if let Some(&v) = ["off", "crisp", "max"].get(idx) {
                cfg.rt_ultra = v.to_owned();
            }
        }
        RowId::SunShadowDistance => {
            if let Some(&v) = ["1x", "1.5x", "2x", "2.5x", "3x"].get(idx) {
                cfg.sun_shadow_distance = v.to_owned();
            }
        }
        RowId::AimSensitivity => {
            if let Some(&v) = ["0.0008", "0.0010", "0.0012", "0.0015", "0.0018", "0.0022", "0.0028"].get(idx) {
                cfg.aim_sensitivity = v.to_owned();
                cfg.bindings_dirty = true;
            }
        }
        RowId::Language => {
            if let Some(&v) = ["en", "de", "fr", "es", "pl", "pt-BR", "tr", "ru", "zh-CN", "zh-TW"].get(idx) {
                cfg.language = v.to_owned();
            }
        }
        _ => return Ok((true, None)),
    }
    cfg.save_all()?;
    cfg.bindings_dirty = false;
    cfg.scan_console_overrides();
    Ok((true, Some("Settings saved".to_owned())))
}

/// Applies an inline segmented-pill option click on the v2 Settings tab.
pub fn apply_inline_choice(
    id: RowId,
    opt_idx: usize,
    cfg: &mut LauncherConfig,
    hw: &HardwareInfo,
) -> Result<Option<String>, String> {
    let is_nv = hw.vendor == crate::hw::GpuVendor::Nvidia;
    match id {
        RowId::Upscaler => {
            let list: &[&str] = if is_nv { &["dlss", "fsr", "off"] } else { &["fsr", "off"] };
            if let Some(&v) = list.get(opt_idx) {
                cfg.upscaler = v.to_owned();
            }
        }
        RowId::FrameGeneration => {
            let list: &[&str] = if is_nv || matches!(cfg.frame_generator.as_str(), "mvfg" | "auto" | "fsr") {
                &["off", "2x", "3x", "4x", "5x", "6x"]
            } else {
                &["off", "2x"]
            };
            if let Some(&v) = list.get(opt_idx) {
                cfg.frame_generation = v.to_owned();
            }
        }
        RowId::FrameGenerator => {
            let list: &[&str] = if is_nv {
                if cfg.xess_fg_dlls_present() {
                    &["auto", "dlss", "fsr", "xess", "mvfg"]
                } else {
                    &["auto", "dlss", "fsr", "mvfg"]
                }
            } else if cfg.xess_fg_dlls_present() {
                &["auto", "fsr", "xess", "mvfg"]
            } else {
                &["auto", "fsr", "mvfg"]
            };
            if let Some(&v) = list.get(opt_idx) {
                cfg.frame_generator = v.to_owned();
                if !matches!(cfg.frame_generator.as_str(), "mvfg" | "auto" | "fsr")
                    && !is_nv
                    && !matches!(cfg.frame_generation.as_str(), "off" | "2x")
                {
                    cfg.frame_generation = "2x".to_owned();
                }
            }
        }
        RowId::NvidiaReflex => {
            if let Some(&v) = ["off", "on", "boost"].get(opt_idx) {
                cfg.reflex = v.to_owned();
            }
        }
        RowId::TextureDetail => {
            if let Some(&v) = ["full", "1 level down", "2 levels down"].get(opt_idx) {
                cfg.texture_detail = v.to_owned();
            }
        }
        RowId::EngineMode => {
            cfg.engine_mode = match opt_idx {
                1 => crate::config::EngineMode::NativeDx12,
                2 => crate::config::EngineMode::Classic,
                _ => crate::config::EngineMode::Auto,
            };
        }
        RowId::DisplayMode => {
            if let Some(&v) = ["borderless", "windowed"].get(opt_idx) {
                cfg.display_mode = v.to_owned();
            }
        }
        RowId::HudPlacement => {
            if let Some(&v) = ["default", "centered", "screen edges"].get(opt_idx) {
                cfg.hud_placement = v.to_owned();
                cfg.ultrawide_virtual_hud = v == "screen edges";
            }
        }
        RowId::HudScale => {
            if let Some(&v) = ["default", "75%", "100%", "125%", "150%", "200%"].get(opt_idx) {
                cfg.hud_scale = v.to_owned();
            }
        }
        RowId::Exposure => {
            if let Some(&v) = ["default", "10", "12", "14", "15", "16", "18", "20", "22", "25"].get(opt_idx) {
                cfg.exposure = v.to_owned();
            }
        }
        RowId::VehicleAutoCenter => {
            if let Some(&v) = ["auto", "on", "off"].get(opt_idx) {
                cfg.vehicle_auto_center = v.to_owned();
                cfg.bindings_dirty = true;
            }
        }
        RowId::PromptIcons => {
            if let Some(&v) = ["auto", "keys", "xbox", "playstation"].get(opt_idx) {
                cfg.prompt_icons = v.to_owned();
                cfg.bindings_dirty = true;
            }
        }
        RowId::ConsoleTarget => {
            let mode = if opt_idx == 1 { GraphicsMode::SeriesS } else { GraphicsMode::SeriesX };
            let msg = cfg.apply_graphics_mode(mode)?;
            return Ok(Some(msg));
        }
        RowId::PedDensity => {
            if let Some(&v) = crate::config::DENSITY_CHOICES.get(opt_idx) {
                cfg.ped_density = v.to_owned();
            }
        }
        RowId::VehicleDensity => {
            if let Some(&v) = crate::config::DENSITY_CHOICES.get(opt_idx) {
                cfg.vehicle_density = v.to_owned();
            }
        }
        RowId::WeatherMode => {
            if let Some(&v) = ["varied", "fix", "off"].get(opt_idx) {
                cfg.weather_mode = v.to_owned();
                if v != "off" {
                    cfg.rain_fix = true;
                }
            }
        }
        RowId::WeatherVariance => {
            if let Some(&v) = ["low", "medium", "high", "extreme"].get(opt_idx) {
                cfg.weather_variance = v.to_owned();
            }
        }
        RowId::PreloadThreads => {
            if let Some(&v) = ["medium", "low", "high", "max"].get(opt_idx) {
                cfg.preload_threads = v.to_owned();
            }
        }
        RowId::KeptMips => {
            if let Some(&v) = ["auto", "512", "1024", "2048"].get(opt_idx) {
                cfg.kept_mips_override = v.to_owned();
            }
        }
        RowId::PerfOverlay => {
            if let Some(&v) = ["0", "mini", "1"].get(opt_idx) {
                cfg.perf_overlay = v.to_owned();
            }
        }
        _ => return Ok(None),
    }
    cfg.save_all()?;
    cfg.bindings_dirty = false;
    cfg.scan_console_overrides();
    Ok(Some("Settings saved".to_owned()))
}

/// Toggles a boolean v2 setting cleanly and persists it to its single source of truth.
pub fn apply_toggle_setting(
    id: RowId,
    cfg: &mut LauncherConfig,
) -> Result<Option<String>, String> {
    match id {
        RowId::RayReconstruction => cfg.ray_reconstruction = !cfg.ray_reconstruction,
        RowId::FrameWarp => cfg.frame_warp = !cfg.frame_warp,
        RowId::AntiLag2 => cfg.amd_anti_lag2 = !cfg.amd_anti_lag2,
        RowId::AdaptiveVrs => cfg.adaptive_vrs = !cfg.adaptive_vrs,
        RowId::FullReflections => cfg.full_reflections = !cfg.full_reflections,
        RowId::ShadowSmoothing => cfg.shadow_smoothing = !cfg.shadow_smoothing,
        RowId::FastSimulation => cfg.fast_simulation = !cfg.fast_simulation,
        RowId::UltraGi => cfg.ultra_gi = !cfg.ultra_gi,
        RowId::RtFarObjects => cfg.rt_far_objects = !cfg.rt_far_objects,
        RowId::AmdAntiLag2 => cfg.amd_antilag2 = !cfg.amd_antilag2,
        RowId::SharpShadows => cfg.sharp_shadows = !cfg.sharp_shadows,
        RowId::RamTrim => cfg.ram_trim = !cfg.ram_trim,
        RowId::SharperTextures => cfg.sharper_textures = !cfg.sharper_textures,
        RowId::DepthOfField => cfg.depth_of_field = !cfg.depth_of_field,
        RowId::MotionBlur => cfg.motion_blur = !cfg.motion_blur,
        RowId::RainFix => cfg.rain_fix = !cfg.rain_fix,
        RowId::MfgUnlocker => cfg.mfg_unlocker = !cfg.mfg_unlocker,
        RowId::Hdr => cfg.hdr = !cfg.hdr,
        RowId::InvertY => {
            cfg.invert_y = !cfg.invert_y;
            cfg.bindings_dirty = true;
        }
        RowId::ScopePrecision => cfg.scope_precision = !cfg.scope_precision,
        RowId::KbmEnabled => cfg.kbm_enabled = !cfg.kbm_enabled,
        RowId::FirstPerson => cfg.first_person = !cfg.first_person,
        RowId::SkipIntro => cfg.skip_intro = !cfg.skip_intro,
        RowId::AudioForceStereo => cfg.audio_force_stereo = !cfg.audio_force_stereo,
        RowId::AudioStereoDownmix => cfg.audio_stereo_downmix = !cfg.audio_stereo_downmix,
        RowId::FeedDirect => cfg.feed_direct = !cfg.feed_direct,
        RowId::KeepGraphicsPipelines => cfg.keep_graphics_pipelines = !cfg.keep_graphics_pipelines,
        RowId::FgDrivingPause => cfg.fg_driving_pause = !cfg.fg_driving_pause,
        RowId::CaptureMode => cfg.capture_mode = !cfg.capture_mode,
        RowId::IndependentFlip => cfg.independent_flip = !cfg.independent_flip,
        RowId::DiscordRpc => cfg.discord_rpc = !cfg.discord_rpc,
        RowId::DiagnosticsMode if cfg.admin_tools_enabled() => cfg.diagnostics_mode = !cfg.diagnostics_mode,
        RowId::DredMode if cfg.admin_tools_enabled() => cfg.dred_mode = !cfg.dred_mode,
        RowId::PgoGenMode if cfg.admin_tools_enabled() => cfg.pgo_gen_mode = !cfg.pgo_gen_mode,
        _ => return Ok(None),
    }
    cfg.save_all()?;
    cfg.bindings_dirty = false;
    cfg.scan_console_overrides();
    Ok(Some("Settings saved".to_owned()))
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
        | RowId::SetupDriver
        | RowId::SetupPagefile
        | RowId::SetupVendorRuntime
        | RowId::SetupHags
        | RowId::SetupGameFiles
        | RowId::SetupShaders
        | RowId::SetupRemappers
        | RowId::SetupRtss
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
        RowId::IndependentFlip => cfg.independent_flip = !cfg.independent_flip,
        RowId::PerfOverlay => {
            cfg.perf_overlay = cycle_str(&cfg.perf_overlay, &["0", "mini", "1"], dir);
        }
        RowId::Resolution => {
            let choices = crate::config::resolution_choices(hw);
            let refs: Vec<&str> = choices.iter().map(String::as_str).collect();
            cfg.resolution = cycle_str(&cfg.resolution, &refs, dir);
        }
        RowId::UltrawideVirtualHud => cfg.ultrawide_virtual_hud = !cfg.ultrawide_virtual_hud,
        RowId::EngineMode => {
            let list = [
                crate::config::EngineMode::Auto,
                crate::config::EngineMode::NativeDx12,
                crate::config::EngineMode::Classic,
            ];
            let cur = list.iter().position(|&m| m == cfg.engine_mode).unwrap_or(0) as isize;
            let next = (cur + dir).rem_euclid(list.len() as isize) as usize;
            cfg.engine_mode = list[next];
        }
        RowId::DisplayMode => {
            cfg.display_mode = cycle_str(&cfg.display_mode, &["borderless", "windowed"], dir);
        }
        RowId::FrameRate => {
            cfg.frame_rate = cycle_str(&cfg.frame_rate, &["default", "240", "165", "144", "120", "90", "60", "40", "30"], dir);
        }
        RowId::Upscaler => {
            let list: &[&str] = if is_nvidia {
                &["dlss", "fsr", "xess", "off"]
            } else {
                &["fsr", "xess", "off"]
            };
            cfg.upscaler = cycle_str(&cfg.upscaler, list, dir);
        }
        RowId::UpscalerMode => {
            cfg.upscaler_mode = cycle_str(
                &cfg.upscaler_mode,
                &["native", "ultra quality", "quality", "balanced", "performance", "ultra performance"],
                dir,
            );
        }
        RowId::DlssPreset => {
            cfg.dlss_preset = cycle_str(&cfg.dlss_preset, &["auto", "e", "j", "k", "l", "m"], dir);
        }
        RowId::UpscalerSharpening => {
            cfg.upscaler_sharpening = cycle_str(&cfg.upscaler_sharpening, &["off", "0.1", "0.2", "0.3", "0.5", "0.7", "1"], dir);
        }
        RowId::TextureDetail => {
            cfg.texture_detail = cycle_str(&cfg.texture_detail, &["full", "1 level down", "2 levels down"], dir);
        }
        RowId::FrameGeneration => {
            let list: &[&str] = if is_nvidia || matches!(cfg.frame_generator.as_str(), "mvfg" | "auto" | "fsr") {
                &["off", "2x", "3x", "4x", "5x", "6x"]
            } else {
                &["off", "2x"]
            };
            cfg.frame_generation = cycle_str(&cfg.frame_generation, list, dir);
        }
        RowId::FrameGenerator => {
            let list: &[&str] = if is_nvidia {
                if cfg.xess_fg_dlls_present() {
                    &["auto", "dlss", "fsr", "xess", "mvfg"]
                } else {
                    &["auto", "dlss", "fsr", "mvfg"]
                }
            } else if cfg.xess_fg_dlls_present() {
                &["auto", "fsr", "xess", "mvfg"]
            } else {
                &["auto", "fsr", "mvfg"]
            };
            cfg.frame_generator = cycle_str(&cfg.frame_generator, list, dir);
            if !is_nvidia
                && !matches!(cfg.frame_generator.as_str(), "mvfg" | "auto" | "fsr")
                && !matches!(cfg.frame_generation.as_str(), "off" | "2x")
            {
                cfg.frame_generation = "2x".to_owned();
            }
        }
        RowId::NvidiaReflex => {
            let cur = if cfg.reflex == "default" { "on" } else { cfg.reflex.as_str() };
            cfg.reflex = cycle_str(cur, &["off", "on", "boost"], dir);
        }
        RowId::HudPlacement => {
            cfg.hud_placement = cycle_str(&cfg.hud_placement, &["default", "centered", "screen edges"], dir);
            cfg.ultrawide_virtual_hud = cfg.hud_placement == "screen edges";
        }
        RowId::HudScale => {
            cfg.hud_scale = cycle_str(&cfg.hud_scale, &["default", "75%", "100%", "125%", "150%", "200%"], dir);
        }
        RowId::Exposure => {
            cfg.exposure = cycle_str(&cfg.exposure, &["default", "10", "12", "14", "15", "16", "18", "20", "22", "25"], dir);
        }
        RowId::AimSensitivity => {
            cfg.aim_sensitivity = cycle_str(
                &cfg.aim_sensitivity,
                &["0.0008", "0.0010", "0.0012", "0.0015", "0.0018", "0.0022", "0.0028"],
                dir,
            );
            cfg.bindings_dirty = true;
        }
        RowId::InvertY => {
            cfg.invert_y = !cfg.invert_y;
            cfg.bindings_dirty = true;
        }
        RowId::VehicleAutoCenter => {
            cfg.vehicle_auto_center = cycle_str(&cfg.vehicle_auto_center, &["auto", "on", "off"], dir);
            cfg.bindings_dirty = true;
        }
        RowId::PromptIcons => {
            cfg.prompt_icons = cycle_str(&cfg.prompt_icons, &["auto", "keys", "xbox", "playstation"], dir);
            cfg.bindings_dirty = true;
        }
        RowId::ScopePrecision => cfg.scope_precision = !cfg.scope_precision,
        RowId::KbmEnabled => cfg.kbm_enabled = !cfg.kbm_enabled,
        RowId::ConsoleTarget => {
            let mode = if cfg.console == "series-x" { GraphicsMode::SeriesS } else { GraphicsMode::SeriesX };
            let msg = cfg.apply_graphics_mode(mode)?;
            return Ok(Some(msg));
        }
        RowId::PedDensity => {
            cfg.ped_density = cycle_str(&cfg.ped_density, crate::config::DENSITY_CHOICES, dir);
        }
        RowId::VehicleDensity => {
            cfg.vehicle_density = cycle_str(&cfg.vehicle_density, crate::config::DENSITY_CHOICES, dir);
        }
        RowId::WeatherMode => {
            cfg.weather_mode = cycle_str(&cfg.weather_mode, &["varied", "fix", "off"], dir);
            if cfg.weather_mode != "off" {
                cfg.rain_fix = true;
            }
        }
        RowId::WeatherVariance => {
            cfg.weather_variance = cycle_str(&cfg.weather_variance, &["low", "medium", "high", "extreme"], dir);
        }
        RowId::FirstPerson => cfg.first_person = !cfg.first_person,
        RowId::Language => {
            cfg.language = cycle_str(
                &cfg.language,
                &["en", "de", "fr", "es", "pl", "pt-BR", "tr", "ru", "zh-CN", "zh-TW"],
                dir,
            );
        }
        RowId::KeptMips => {
            cfg.kept_mips_override = cycle_str(&cfg.kept_mips_override, &["auto", "512", "1024", "2048"], dir);
        }
        RowId::FeedDirect => cfg.feed_direct = !cfg.feed_direct,
        RowId::KeepGraphicsPipelines => cfg.keep_graphics_pipelines = !cfg.keep_graphics_pipelines,
        RowId::MotionBlur => cfg.motion_blur = !cfg.motion_blur,
        RowId::RainFix => cfg.rain_fix = !cfg.rain_fix,
        RowId::MfgUnlocker => cfg.mfg_unlocker = !cfg.mfg_unlocker,
        RowId::RayReconstruction => cfg.ray_reconstruction = !cfg.ray_reconstruction,
        RowId::FrameWarp => cfg.frame_warp = !cfg.frame_warp,
        RowId::AdaptiveVrs => cfg.adaptive_vrs = !cfg.adaptive_vrs,
        RowId::FullReflections => cfg.full_reflections = !cfg.full_reflections,
        RowId::ShadowSmoothing => cfg.shadow_smoothing = !cfg.shadow_smoothing,
        RowId::FastSimulation => cfg.fast_simulation = !cfg.fast_simulation,
        RowId::UltraGi => cfg.ultra_gi = !cfg.ultra_gi,
        RowId::RtFarObjects => cfg.rt_far_objects = !cfg.rt_far_objects,
        RowId::AmdAntiLag2 => cfg.amd_antilag2 = !cfg.amd_antilag2,
        RowId::SharpShadows => cfg.sharp_shadows = !cfg.sharp_shadows,
        RowId::RamTrim => cfg.ram_trim = !cfg.ram_trim,
        RowId::SharperTextures => cfg.sharper_textures = !cfg.sharper_textures,
        RowId::TreeLodScale => {
            cfg.tree_lod_scale = cycle_str(
                &cfg.tree_lod_scale,
                &["1x", "2x", "3x", "4x", "5x", "6x", "7x", "8x", "9x", "10x"],
                dir,
            );
        }
        RowId::RtUltra => {
            cfg.rt_ultra = cycle_str(&cfg.rt_ultra, &["off", "crisp", "max"], dir);
        }
        RowId::SunShadowDistance => {
            cfg.sun_shadow_distance = cycle_str(
                &cfg.sun_shadow_distance,
                &["1x", "1.5x", "2x", "2.5x", "3x"],
                dir,
            );
        }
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
        RowId::AudioStereoDownmix => cfg.audio_stereo_downmix = !cfg.audio_stereo_downmix,
        RowId::DiscordRpc => cfg.discord_rpc = !cfg.discord_rpc,
        RowId::FgDrivingPause => cfg.fg_driving_pause = !cfg.fg_driving_pause,
        RowId::DiagnosticsMode => {
            if cfg.admin_tools_enabled() {
                cfg.diagnostics_mode = !cfg.diagnostics_mode;
            }
        }
        RowId::DredMode => {
            if cfg.admin_tools_enabled() {
                cfg.dred_mode = !cfg.dred_mode;
            }
        }
        RowId::PgoGenMode => {
            if cfg.admin_tools_enabled() {
                cfg.pgo_gen_mode = !cfg.pgo_gen_mode;
            }
        }
        RowId::ModItem(idx) => {
            let msg = cfg.toggle_mod(idx)?;
            return Ok(Some(msg));
        }
    }
    cfg.save_all()?;
    cfg.bindings_dirty = false;
    cfg.scan_console_overrides();
    Ok(Some("Settings saved".to_owned()))
}

/// Resets a single setting back to Hurricane's vendor-adaptive default.
pub fn reset_single_setting(id: RowId, cfg: &mut LauncherConfig, hw: &HardwareInfo) -> Result<Option<String>, String> {
    let is_nv = hw.vendor == crate::hw::GpuVendor::Nvidia;
    let def_upsc = match hw.vendor {
        crate::hw::GpuVendor::Nvidia => "dlss",
        crate::hw::GpuVendor::Intel if cfg.root_dir.join("bin").join("xess").join("libxess.dll").is_file() => "xess",
        _ => "fsr",
    };
    match id {
        RowId::Upscaler => cfg.upscaler = def_upsc.to_owned(),
        RowId::UpscalerMode => cfg.upscaler_mode = "quality".to_owned(),
        RowId::DlssPreset => cfg.dlss_preset = "auto".to_owned(),
        RowId::UpscalerSharpening => cfg.upscaler_sharpening = "0.2".to_owned(),
        RowId::TextureDetail => cfg.texture_detail = "full".to_owned(),
        RowId::FrameGeneration => cfg.frame_generation = "2x".to_owned(),
        RowId::FrameGenerator => cfg.frame_generator = if is_nv { "dlss" } else { "fsr" }.to_owned(),
        RowId::RayReconstruction => cfg.ray_reconstruction = false,
        RowId::FrameWarp => cfg.frame_warp = false,
        RowId::NvidiaReflex => cfg.reflex = "boost".to_owned(),
        RowId::AntiLag2 => cfg.amd_anti_lag2 = true,
        RowId::AdaptiveVrs => cfg.adaptive_vrs = false,
        RowId::FullReflections => cfg.full_reflections = false,
        RowId::ShadowSmoothing => cfg.shadow_smoothing = false,
        RowId::FastSimulation => cfg.fast_simulation = true,
        RowId::TreeLodScale => cfg.tree_lod_scale = "1x".to_owned(),
        RowId::RtUltra => cfg.rt_ultra = "off".to_owned(),
        RowId::UltraGi => cfg.ultra_gi = false,
        RowId::RtFarObjects => cfg.rt_far_objects = false,
        RowId::AmdAntiLag2 => cfg.amd_antilag2 = true,
        RowId::SharpShadows => cfg.sharp_shadows = false,
        RowId::RamTrim => cfg.ram_trim = true,
        RowId::SunShadowDistance => cfg.sun_shadow_distance = "1x".to_owned(),
        RowId::SharperTextures => cfg.sharper_textures = false,
        RowId::DepthOfField => cfg.depth_of_field = true,
        RowId::MotionBlur => cfg.motion_blur = true,
        RowId::RainFix => cfg.rain_fix = true,
        RowId::WeatherMode => {
            cfg.weather_mode = "varied".to_owned();
            cfg.rain_fix = true;
        }
        RowId::WeatherVariance => cfg.weather_variance = "high".to_owned(),
        RowId::MfgUnlocker => cfg.mfg_unlocker = false,
        RowId::EngineMode => cfg.engine_mode = crate::config::EngineMode::Auto,
        RowId::Resolution => cfg.resolution = "default".to_owned(),
        RowId::DisplayMode => cfg.display_mode = "borderless".to_owned(),
        RowId::FrameRate => cfg.frame_rate = "default".to_owned(),
        RowId::Hdr => cfg.hdr = false,
        RowId::HudPlacement => {
            cfg.hud_placement = "default".to_owned();
            cfg.ultrawide_virtual_hud = false;
        }
        RowId::HudScale => cfg.hud_scale = "default".to_owned(),
        RowId::Exposure => cfg.exposure = "default".to_owned(),
        RowId::AimSensitivity => {
            cfg.aim_sensitivity = "0.0015".to_owned();
            cfg.bindings_dirty = true;
        }
        RowId::InvertY => {
            cfg.invert_y = false;
            cfg.bindings_dirty = true;
        }
        RowId::VehicleAutoCenter => {
            cfg.vehicle_auto_center = "auto".to_owned();
            cfg.bindings_dirty = true;
        }
        RowId::PromptIcons => {
            cfg.prompt_icons = "auto".to_owned();
            cfg.bindings_dirty = true;
        }
        RowId::ScopePrecision => cfg.scope_precision = false,
        RowId::KbmEnabled => cfg.kbm_enabled = true,
        RowId::ConsoleTarget => {
            let msg = cfg.apply_graphics_mode(GraphicsMode::SeriesX)?;
            return Ok(Some(msg));
        }
        RowId::PedDensity => cfg.ped_density = "100%".to_owned(),
        RowId::VehicleDensity => cfg.vehicle_density = "100%".to_owned(),
        RowId::FirstPerson => cfg.first_person = false,
        RowId::Language => cfg.language = "en".to_owned(),
        RowId::AudioForceStereo => cfg.audio_force_stereo = false,
        RowId::AudioStereoDownmix => cfg.audio_stereo_downmix = false,
        RowId::SkipIntro => cfg.skip_intro = true,
        RowId::PerfOverlay => cfg.perf_overlay = "0".to_owned(),
        RowId::CaptureMode => cfg.capture_mode = false,
        RowId::IndependentFlip => cfg.independent_flip = true,
        RowId::DiscordRpc => cfg.discord_rpc = true,
        RowId::PreloadThreads => cfg.preload_threads = "medium".to_owned(),
        RowId::KeptMips => cfg.kept_mips_override = "auto".to_owned(),
        RowId::FeedDirect => cfg.feed_direct = true,
        RowId::KeepGraphicsPipelines => cfg.keep_graphics_pipelines = false,
        RowId::FgDrivingPause => cfg.fg_driving_pause = false,
        RowId::DiagnosticsMode => cfg.diagnostics_mode = false,
        RowId::DredMode => cfg.dred_mode = false,
        RowId::PgoGenMode => cfg.pgo_gen_mode = false,
        _ => return Ok(None),
    }
    cfg.save_all()?;
    cfg.bindings_dirty = false;
    cfg.scan_console_overrides();
    Ok(Some("Reset setting to Hurricane default".to_owned()))
}

/// Resets all settings belonging to the currently active Settings sub-tab.
pub fn reset_settings_subtab(sub: SettingsSubTab, cfg: &mut LauncherConfig, hw: &HardwareInfo) -> Result<String, String> {
    let ids: &[RowId] = match sub {
        SettingsSubTab::Graphics => &[
            RowId::Upscaler,
            RowId::UpscalerMode,
            RowId::DlssPreset,
            RowId::UpscalerSharpening,
            RowId::TextureDetail,
            RowId::FrameGeneration,
            RowId::FrameGenerator,
            RowId::RayReconstruction,
            RowId::FrameWarp,
            RowId::NvidiaReflex,
            RowId::AntiLag2,
            RowId::AdaptiveVrs,
            RowId::FullReflections,
            RowId::ShadowSmoothing,
            RowId::FastSimulation,
            RowId::TreeLodScale,
            RowId::RtUltra,
            RowId::UltraGi,
            RowId::SunShadowDistance,
            RowId::SharperTextures,
            RowId::DepthOfField,
            RowId::MotionBlur,
            RowId::RainFix,
            RowId::WeatherMode,
            RowId::WeatherVariance,
            RowId::MfgUnlocker,
        ],
        SettingsSubTab::Display => &[
            RowId::EngineMode,
            RowId::Resolution,
            RowId::DisplayMode,
            RowId::FrameRate,
            RowId::Hdr,
            RowId::HudScale,
            RowId::Exposure,
            RowId::IndependentFlip,
            RowId::CaptureMode,
        ],
        SettingsSubTab::Controls => &[
            RowId::AimSensitivity,
            RowId::InvertY,
            RowId::VehicleAutoCenter,
            RowId::PromptIcons,
            RowId::ScopePrecision,
            RowId::KbmEnabled,
        ],
        SettingsSubTab::Game => &[
            RowId::PedDensity,
            RowId::VehicleDensity,
            RowId::FirstPerson,
        ],
        SettingsSubTab::Launcher => &[
            RowId::SkipIntro,
            RowId::PerfOverlay,
            RowId::DiscordRpc,
        ],
        SettingsSubTab::Advanced => &[
            RowId::DepthOfField,
            RowId::MotionBlur,
            RowId::UpscalerSharpening,
            RowId::WeatherMode,
            RowId::WeatherVariance,
            RowId::SunShadowDistance,
            RowId::ShadowSmoothing,
            RowId::TreeLodScale,
            RowId::SharperTextures,
            RowId::FastSimulation,
            RowId::DlssPreset,
            RowId::RtFarObjects,
            RowId::AmdAntiLag2,
            RowId::SharpShadows,
            RowId::RamTrim,
            RowId::PreloadThreads,
            RowId::KeptMips,
            RowId::FgDrivingPause,
            RowId::AdaptiveVrs,
            RowId::FrameWarp,
            RowId::DiagnosticsMode,
            RowId::DredMode,
            RowId::PgoGenMode,
        ],
    };
    for &id in ids {
        let _ = reset_single_setting(id, cfg, hw)?;
    }
    if sub == SettingsSubTab::Graphics {
        let _ = cfg.apply_graphics_mode(GraphicsMode::SeriesX)?;
    }
    Ok(format!("Reset {} section to Hurricane defaults", sub.label()))
}

fn frame_generator_short(cfg: &LauncherConfig, hw: &HardwareInfo) -> &'static str {
    let is_nvidia = hw.vendor == crate::hw::GpuVendor::Nvidia;
    let is_intel = hw.vendor == crate::hw::GpuVendor::Intel;
    match cfg.frame_generator.as_str() {
        "dlss" if is_nvidia => "DLSS",
        "fsr" => "FSR",
        "xess" => "XeSS",
        "mvfg" => "MVFG",
        "auto" => "Auto",
        _ if is_nvidia => "DLSS",
        _ if is_intel && cfg.xess_fg_dlls_present() => "XeSS",
        _ => "FSR",
    }
}

fn frame_generator_label(cfg: &LauncherConfig, hw: &HardwareInfo) -> String {
    match frame_generator_short(cfg, hw) {
        "DLSS" => "NVIDIA DLSS".into(),
        "XeSS" => "Intel XeSS".into(),
        "MVFG" => "Hurricane MVFG (2x–6x)".into(),
        "Auto" if hw.vendor == crate::hw::GpuVendor::Nvidia => "Auto (DLSS)".into(),
        "Auto" => "Auto (FSR 2x / MVFG 3x–6x)".into(),
        _ => "AMD FSR 3.1".into(),
    }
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
    fn GetStockObject(i: i32) -> *mut c_void;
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
const SYSTEM_FONT: i32 = 13;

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
    gdi_dirty: bool,
    pub update_popup_max_scroll: usize,
    pub list_max_scroll: usize,
    pub list_visible_rows: usize,
}

impl Canvas {
    fn create_dib(dc: *mut c_void, w: u32, h: u32) -> Option<(*mut c_void, *mut u8)> {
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
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                return None;
            }
            Some((bitmap, bits.cast()))
        }
    }

    pub fn new(w: u32, h: u32) -> Option<Self> {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let Some((bitmap, bits)) = Self::create_dib(dc, w, h) else {
                DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Self {
                dc,
                bitmap,
                old,
                bits,
                w: w as i32,
                h: h as i32,
                fonts: HashMap::new(),
                metrics: HashMap::new(),
                gdi_dirty: false,
                update_popup_max_scroll: 0,
                list_max_scroll: 0,
                list_visible_rows: 10,
            })
        }
    }

    /// Resizes the backing DIB in-place on the existing HDC (zero DC/font churn,
    /// zero leaked HFONT handles across live border drags).
    pub fn resize(&mut self, w: u32, h: u32) -> bool {
        let (w, h) = (w.max(1), h.max(1));
        if self.size() == (w, h) {
            return true;
        }
        let Some((new_bmp, new_bits)) = Self::create_dib(self.dc, w, h) else {
            return false;
        };
        unsafe {
            if self.gdi_dirty {
                GdiFlush();
                self.gdi_dirty = false;
            }
            SelectObject(self.dc, new_bmp);
            DeleteObject(self.bitmap);
            // Cap cached font sizes across continuous drag-resizes so GDI handle
            // count stays strictly bounded without thrashing steady-state frames.
            if self.fonts.len() > 64 {
                SelectObject(self.dc, GetStockObject(SYSTEM_FONT));
                for f in self.fonts.values() {
                    DeleteObject(*f);
                }
                self.fonts.clear();
                self.metrics.clear();
            }
        }
        self.bitmap = new_bmp;
        self.bits = new_bits;
        self.w = w as i32;
        self.h = h as i32;
        true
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
            if self.gdi_dirty {
                GdiFlush();
                self.gdi_dirty = false;
            }
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    fn clear(&mut self, (r, g, b): Rgb) {
        let bgra = u32::from_le_bytes([b, g, r, 255]);
        let len = (self.w * self.h) as usize;
        unsafe {
            if self.gdi_dirty {
                GdiFlush();
                self.gdi_dirty = false;
            }
            let slice = std::slice::from_raw_parts_mut(self.bits.cast::<u32>(), len);
            slice.fill(bgra);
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
        self.gdi_dirty = true;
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
        if ix0 >= ix1 || iy0 >= iy1 || a <= 0.001 {
            return;
        }
        if a >= 0.999 {
            let bgra = u32::from_le_bytes([rgb.2, rgb.1, rgb.0, 255]);
            let px = self.px();
            // SAFETY: DIB section is 32-bit aligned (w * h * 4 bytes).
            let u32_px = unsafe { std::slice::from_raw_parts_mut(px.as_mut_ptr().cast::<u32>(), (w * h) as usize) };
            let uw = w as usize;
            let ux0 = ix0 as usize;
            let ux1 = ix1 as usize;
            for y in iy0..iy1 {
                let row = y as usize * uw;
                u32_px[row + ux0..row + ux1].fill(bgra);
            }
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
        if ix0 >= ix1 || iy0 >= iy1 || a <= 0.001 {
            return;
        }
        let span = (y1 - y0).max(1.0);
        let px = self.px();
        if a >= 0.999 {
            let u32_px = unsafe { std::slice::from_raw_parts_mut(px.as_mut_ptr().cast::<u32>(), (w * h) as usize) };
            let uw = w as usize;
            let ux0 = ix0 as usize;
            let ux1 = ix1 as usize;
            for y in iy0..iy1 {
                let t = ((y as f32 + 0.5 - y0) / span).clamp(0.0, 1.0);
                let rgb = lerp_rgb(top, bot, t);
                let bgra = u32::from_le_bytes([rgb.2, rgb.1, rgb.0, 255]);
                let row = y as usize * uw;
                u32_px[row + ux0..row + ux1].fill(bgra);
            }
            return;
        }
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
        if a <= 0.001 || x1 <= x0 || y1 <= y0 {
            return;
        }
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
        let flat_x0 = ((x0 + r + 1.0).ceil() as i32).clamp(ix0, ix1);
        let flat_x1 = ((x1 - r - 1.0).floor() as i32).clamp(ix0, ix1);
        let opaque = a >= 0.999;
        let bgra = u32::from_le_bytes([rgb.2, rgb.1, rgb.0, 255]);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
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
                if opaque {
                    let dst = unsafe {
                        std::slice::from_raw_parts_mut(
                            px.as_mut_ptr().add((row + flat_x0 as usize) * 4).cast::<u32>(),
                            (flat_x1 - flat_x0) as usize,
                        )
                    };
                    dst.fill(bgra);
                } else {
                    for x in flat_x0..flat_x1 {
                        blend_px(&mut px[(row + x as usize) * 4..], rgb, a);
                    }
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

    fn rounded_rect_grad_h(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, left: Rgb, right: Rgb, a: f32) {
        if a <= 0.001 || x1 <= x0 || y1 <= y0 {
            return;
        }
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
        let flat_x0 = ((x0 + r + 1.0).ceil() as i32).clamp(ix0, ix1);
        let flat_x1 = ((x1 - r - 1.0).floor() as i32).clamp(ix0, ix1);
        let opaque = a >= 0.999;
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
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
                        let t = ((pxc - x0) / span).clamp(0.0, 1.0);
                        blend_px(&mut px[(row + x as usize) * 4..], lerp_rgb(left, right, t), a * cov);
                    }
                }
                if opaque {
                    for x in flat_x0..flat_x1 {
                        let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
                        let rgb = lerp_rgb(left, right, t);
                        let i = (row + x as usize) * 4;
                        px[i] = rgb.2;
                        px[i + 1] = rgb.1;
                        px[i + 2] = rgb.0;
                        px[i + 3] = 255;
                    }
                } else {
                    for x in flat_x0..flat_x1 {
                        let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
                        blend_px(&mut px[(row + x as usize) * 4..], lerp_rgb(left, right, t), a);
                    }
                }
                for x in flat_x1..ix1 {
                    let pxc = x as f32 + 0.5;
                    let qx = (pxc - cx).abs() - hx;
                    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.001 {
                        let t = ((pxc - x0) / span).clamp(0.0, 1.0);
                        blend_px(&mut px[(row + x as usize) * 4..], lerp_rgb(left, right, t), a * cov);
                    }
                }
            } else {
                for x in ix0..ix1 {
                    let pxc = x as f32 + 0.5;
                    let qx = (pxc - cx).abs() - hx;
                    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.001 {
                        let t = ((pxc - x0) / span).clamp(0.0, 1.0);
                        blend_px(&mut px[(row + x as usize) * 4..], lerp_rgb(left, right, t), a * cov);
                    }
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
        let c0: Rgb = (0xFF, 0x5F, 0xA2);
        let c1: Rgb = PINK;
        let c2: Rgb = PEACH;
        for petal in 0..5 {
            let base_a = petal as f32 * std::f32::consts::TAU / 5.0 - 0.55;
            for step in 0..9 {
                let t = step as f32 / 8.0;
                let ang = base_a + t * 1.18;
                let rad = r * (0.24 + 0.68 * t);
                let px = cx + ang.cos() * rad;
                let py = cy + ang.sin() * rad;
                let dot_r = (r * (0.26 - 0.14 * t)).max(r * 0.085);
                let col = if t < 0.5 { lerp_rgb(c0, c1, t * 2.0) } else { lerp_rgb(c1, c2, (t - 0.5) * 2.0) };
                self.circle(px, py, dot_r, col, 0.98);
            }
        }
        self.circle(cx, cy, r * 0.28, (0xFF, 0x7A, 0xB3), 0.98);
        self.circle(cx, cy, r * 0.18, (0x12, 0x09, 0x1E), 1.0);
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

    #[allow(dead_code)]
    fn draw_nav_icon(&mut self, tab: Tab, cx: f32, cy: f32, sz: f32, col: Rgb) {
        let t = (sz * 0.11).max(1.0);
        let r = sz * 0.44;
        match tab {
            Tab::Play => {
                let a = (cx - r * 0.45, cy - r * 0.72);
                let b = (cx - r * 0.45, cy + r * 0.72);
                let c = (cx + r * 0.78, cy);
                self.aa_seg(a, b, t, col, 0.96);
                self.aa_seg(b, c, t, col, 0.96);
                self.aa_seg(c, a, t, col, 0.96);
            }
            Tab::Settings => {
                for dy in [-r * 0.62, 0.0, r * 0.62] {
                    self.aa_seg((cx - r * 0.85, cy + dy), (cx + r * 0.85, cy + dy), t * 0.9, col, 0.88);
                }
                self.circle(cx - r * 0.25, cy - r * 0.62, t * 1.9, col, 0.96);
                self.circle(cx + r * 0.30, cy, t * 1.9, col, 0.96);
                self.circle(cx - r * 0.10, cy + r * 0.62, t * 1.9, col, 0.96);
            }
            Tab::Shaders => {
                let a = (cx - r * 0.55, cy - r * 0.80);
                let b = (cx - r * 0.55, cy + r * 0.80);
                let c = (cx + r * 0.85, cy);
                self.aa_seg(a, b, t, col, 0.96);
                self.aa_seg(b, c, t, col, 0.96);
                self.aa_seg(c, a, t, col, 0.96);
            }
            Tab::Mods => {
                let g = r * 0.18;
                self.rounded_outline(cx - r, cy - r, cx - g, cy - g, sz * 0.08, t * 1.2, col, 0.92);
                self.rounded_outline(cx + g, cy - r, cx + r, cy - g, sz * 0.08, t * 1.2, col, 0.92);
                self.rounded_outline(cx - r, cy + g, cx - g, cy + r, sz * 0.08, t * 1.2, col, 0.92);
            }
            Tab::Saves => {
                self.rounded_outline(cx - r * 0.82, cy - r * 0.82, cx + r * 0.82, cy + r * 0.82, r * 0.82, t * 1.3, col, 0.88);
            }
            Tab::System => {
                self.aa_seg((cx - r * 0.72, cy + r * 0.05), (cx - r * 0.15, cy + r * 0.62), t * 1.2, col, 0.96);
                self.aa_seg((cx - r * 0.15, cy + r * 0.62), (cx + r * 0.82, cy - r * 0.55), t * 1.2, col, 0.96);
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
        self.paint_v2(cfg, hw, ui)
    }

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
            "Drag & drop .zip / .7z / .rar / .asi / .dll / .lua / .luau mods here (ViceHook, ScriptHookVI & VISE). Missing runtimes install automatically.",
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

        let vise_mark = if cfg.vise_enabled {
            "✓"
        } else if cfg.has_vise {
            "Off"
        } else {
            "—"
        };
        let rt_txt = format!(
            "ViceHook {}  ·  ScriptHookVI {}  ·  VISE {}",
            if cfg.has_vice_hook { "✓" } else { "—" },
            if cfg.has_script_hook_vi { "✓" } else { "—" },
            vise_mark,
        );
        let rt_w = self.width(&rt_txt, btn_font) + s(20.0);
        let rt_x1 = x1 - s(14.0);
        let rt_x0 = rt_x1 - rt_w;
        let rt_h = s(24.0);
        self.rounded_rect(rt_x0, dmid - rt_h * 0.5, rt_x1, dmid + rt_h * 0.5, tag_r, RECESS_BG, 0.98);
        self.rounded_outline(rt_x0, dmid - rt_h * 0.5, rt_x1, dmid + rt_h * 0.5, tag_r, one, BORDER_SUBTLE, 1.0);
        let rt_col = if cfg.has_vise && !cfg.vise_enabled {
            AMBER
        } else if cfg.has_vice_hook || cfg.has_script_hook_vi || cfg.vise_enabled {
            MINT
        } else {
            LILAC
        };
        self.text_center((rt_x0 + rt_x1) * 0.5, dmid, &rt_txt, btn_font, rt_col);

        let droom = (rt_x0 - x0 - s(28.0)).max(s(120.0));
        let dt_fit = self.fitted("Drag & Drop Any Mod (.ZIP / .ASI / .DLL / .LUAU / Folder) — or Click to Browse", bold_font, droom);
        let ds_fit = self.fitted(
            "Auto-routes ViceHook/ScriptHookVI -> mods\\ and VISE plugins/Luau/packages -> bin\\ · Auto-detects runtimes",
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

                // Left status dot + mod name + PE / VISE dependency check
                let vise_paused_warn = matches!(
                    m.kind,
                    crate::config::ModKind::VisePlugin
                        | crate::config::ModKind::ViseScript
                        | crate::config::ModKind::VisePackage
                ) && m.enabled
                    && cfg.has_vise
                    && !cfg.vise_enabled;
                let warn_row = m.vise_only || !m.missing_deps.is_empty() || vise_paused_warn;
                let dot_col = if warn_row { AMBER } else if m.enabled { MINT } else { DIM };
                self.circle(rx0 + s(12.0), rmid, s(3.8), dot_col, 0.98);

                let tx = rx0 + s(24.0);
                let troom = (tg_x0 - tx - s(14.0)).max(s(80.0));
                let title_str = if m.display_name.is_empty() { m.name.as_str() } else { m.display_name.as_str() };
                let name_fit = self.fitted(title_str, bold_font, troom);
                self.text(tx, rmid - s(8.0), &name_fit, bold_font, if m.enabled { WHITE } else { LILAC });

                let file_summary = if m.members.len() > 1 {
                    let names: Vec<&str> = m.members.iter().map(|mm| mm.name.as_str()).collect();
                    format!("{} files ({})", m.members.len(), names.join(", "))
                } else {
                    m.name.clone()
                };

                let dep_line = match m.kind {
                    crate::config::ModKind::VisePlugin => {
                        if !m.missing_deps.is_empty() {
                            format!("{file_summary} · Missing VISE Loader — click Install VISE")
                        } else if vise_paused_warn {
                            format!("VISE Plugin ({file_summary}) · VISE Loader is paused")
                        } else if m.name.eq_ignore_ascii_case("vise-menu.asi") {
                            let ver = m.version.as_deref().map(|v| format!("{v} · ")).unwrap_or_default();
                            format!("{ver}Built-in VISE menu (Insert key) · bin\\plugins\\vise-menu.asi")
                        } else {
                            format!("VISE Plugin · bin\\plugins\\ · {file_summary}")
                        }
                    }
                    crate::config::ModKind::ViseScript => {
                        if !m.missing_deps.is_empty() {
                            format!("{file_summary} · Missing VISE Loader — click Install VISE")
                        } else if vise_paused_warn {
                            format!("VISE Luau Script ({file_summary}) · VISE Loader is paused")
                        } else {
                            format!("VISE Luau Script · bin\\scripts\\ · {file_summary}")
                        }
                    }
                    crate::config::ModKind::VisePackage => {
                        let ver = m.version.as_deref().map(|v| format!("{v} · ")).unwrap_or_default();
                        if !m.missing_deps.is_empty() {
                            format!("{ver}VISE Package ({}) · Missing VISE Loader", m.name)
                        } else if vise_paused_warn {
                            format!("{ver}VISE Package ({}) · VISE Loader is paused", m.name)
                        } else {
                            format!("{ver}VISE Package · bin\\packages\\{}\\", m.name)
                        }
                    }
                    crate::config::ModKind::ViceLuaScript => {
                        if !m.missing_deps.is_empty() {
                            format!("ViceLua Script (mods\\scripts\\{}\\) · Missing ViceHook / ViceLua — click Fix Missing Deps", m.name)
                        } else {
                            format!("ViceLua Script · mods\\scripts\\{}\\main.lua", m.name)
                        }
                    }
                    crate::config::ModKind::Native => {
                        if m.vise_only {
                            format!("{file_summary} · VISE-only plugin in mods\\ — re-drop to move to bin\\plugins\\")
                        } else if !m.missing_deps.is_empty() {
                            format!("{file_summary} · Missing runtime: {} — click Fix Missing Deps", m.missing_deps.join(", "))
                        } else if m.installer_dir.is_some() {
                            let ver = m.version.as_deref().map(|v| format!("{v} · ")).unwrap_or_default();
                            format!("{ver}{file_summary} · Remove runs Uninstall.bat")
                        } else if !m.required_deps.is_empty() {
                            let ver = m.version.as_deref().map(|v| format!("{v} · ")).unwrap_or_default();
                            format!("{ver}{file_summary} · {} present", m.required_deps.join(", "))
                        } else if let Some(ref v) = m.version {
                            format!("{v} · mods\\ · {file_summary}")
                        } else {
                            format!("mods\\ · {file_summary}")
                        }
                    }
                };
                let dfit = self.fitted(&dep_line, body_font, troom);
                self.text(tx, rmid + s(9.5), &dfit, body_font, if warn_row { AMBER } else { DIM });

                ry += row_h;
            }
        }

        // Paint Bottom Core Runtimes Strip (1-click ViceHook, ScriptHookVI & VISE install/repair + VISE toggle)
        if rt_bar_y0 + rt_bar_h <= y1 + 2.0 {
            let manifest = crate::mods::load_manifest(&cfg.root_dir);
            self.rounded_rect(x0, rt_bar_y0, x1, rt_bar_y0 + rt_bar_h, card_r, CARD_TOP, 0.98);
            self.rounded_outline(x0, rt_bar_y0, x1, rt_bar_y0 + rt_bar_h, card_r, one, BORDER_SUBTLE, 1.0);
            let bmid = rt_bar_y0 + rt_bar_h * 0.5;
            let mut bx = x1 - s(10.0);
            let bh = s(25.0);
            let by0 = bmid - bh * 0.5;

            if cfg.has_vise {
                let tlbl = if cfg.vise_enabled { "VISE: ON" } else { "VISE: OFF" };
                let tbw = self.width(tlbl, btn_font) + s(18.0);
                let tbx0 = bx - tbw;
                let tact = Action::ToggleViseLoader;
                let thov = !blocked && ui.hover_action == Some(tact);
                if cfg.vise_enabled {
                    self.rounded_rect(tbx0, by0, bx, by0 + bh, tag_r, if thov { ELEV_BG } else { MINT_BG }, 0.98);
                    self.rounded_outline(tbx0, by0, bx, by0 + bh, tag_r, one, MINT, 0.85);
                    self.text_center((tbx0 + bx) * 0.5, bmid, tlbl, btn_font, MINT);
                } else {
                    self.rounded_rect(tbx0, by0, bx, by0 + bh, tag_r, if thov { ELEV_BG } else { AMBER_BG }, 0.98);
                    self.rounded_outline(tbx0, by0, bx, by0 + bh, tag_r, one, AMBER, 0.85);
                    self.text_center((tbx0 + bx) * 0.5, bmid, tlbl, btn_font, AMBER);
                }
                if !blocked {
                    hits.push(HitRect { x0: tbx0, y0: by0, x1: bx, y1: by0 + bh, action: tact, row_idx: None });
                }
                bx = tbx0 - s(6.0);
            }

            for (cidx, cm) in ui.mod_catalog.iter().enumerate().filter(|(_, cm)| cm.is_runtime).rev() {
                let installed = crate::mods::is_catalog_mod_installed(&cfg.root_dir, cm, &manifest);
                let update_ready = crate::mods::runtime_update_available(&cfg.root_dir, cm, &manifest);
                let short_name = match cm.id.as_str() {
                    "vicehook" => "ViceHook",
                    "scripthookvi" => "ScriptHookVI",
                    "vise" => "VISE",
                    _ => cm.name.as_str(),
                };
                let lbl = if update_ready {
                    format!("Update {short_name} ({})", cm.version)
                } else if installed {
                    format!("{short_name} ✓")
                } else {
                    format!("Install {short_name}")
                };
                let bw = self.width(&lbl, btn_font) + s(18.0);
                let bx0 = bx - bw;
                let act = Action::InstallCatalogMod(cidx);
                let hov = !blocked && ui.hover_action == Some(act);
                if update_ready {
                    self.rounded_rect(bx0, by0, bx, by0 + bh, tag_r, if hov { AMBER } else { AMBER_BG }, 0.98);
                    self.rounded_outline(bx0, by0, bx, by0 + bh, tag_r, one, AMBER, 0.95);
                    self.text_center((bx0 + bx) * 0.5, bmid, &lbl, btn_font, if hov { SELECT_INK } else { AMBER });
                } else if installed {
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
            let rfit = self.fitted("Core Runtimes (Auto-Checked · 1-Click Update)", body_font, (bx - x0 - s(24.0)).max(s(80.0)));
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
        let ver_txt = format!(
            "{} → {}",
            BUILD_TAG.to_ascii_uppercase(),
            crate::updater::display_tag(&rel.tag).to_ascii_uppercase()
        );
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
            SelectObject(self.dc, GetStockObject(SYSTEM_FONT));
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
            } else if setup.shader_dxil_count == 0 {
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
                    summary: if setup.shader_heap_count > 0 {
                        format!(
                            "All {} Hurricane shader files ({} large-heap variants) are in place with no extra packs detected.",
                            setup.shader_dxil_count, setup.shader_heap_count
                        )
                    } else {
                        format!(
                            "All {} Hurricane shader files are in place with no extra packs detected.",
                            setup.shader_dxil_count
                        )
                    },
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
        RowId::SetupRtss => {
            let lvl = setup.rtss_level();
            if lvl == CheckLevel::Warn {
                SetupGuideInfo {
                    level: lvl,
                    title: "RivaTuner (RTSS) Overlay Active".into(),
                    summary: "RivaTuner Statistics Server (MSI Afterburner overlay) hooks the same display swapchain as FSR/DLSS Frame Generation, causing stutters and frame drops.".into(),
                    steps: vec![
                        "Click Exclude Automatically below to add a Hurricane exception in RTSS (MSI Afterburner stays running for fan curves/OC).".into(),
                        "If Windows asks for Admin permission, click Yes (RTSS stores its profiles in Program Files).".into(),
                        "Manual way: open RivaTuner → click Add → pick bin\\larp-hurricane.exe → set Application detection level to None.".into(),
                    ],
                    primary: Some(("Exclude Automatically".into(), Action::FixRtssExclude)),
                    secondary: Some(("Rescan".into(), Action::RescanPcSetup)),
                }
            } else {
                SetupGuideInfo {
                    level: lvl,
                    title: if setup.rtss_excluded {
                        "RivaTuner (RTSS) Excluded".into()
                    } else {
                        "No RivaTuner Conflict".into()
                    },
                    summary: if setup.rtss_excluded {
                        "Hurricane is excluded in RivaTuner Statistics Server (EnableHooking=0) — Frame Generation runs cleanly without RTSS hook overhead.".into()
                    } else {
                        "RivaTuner Statistics Server is not running. Use Hurricane's built-in F9 FPS counter instead.".into()
                    },
                    steps: vec!["Nothing to change here.".into()],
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
            native_dx12: Default::default(),
        };
        let fake_root = std::env::temp_dir().join(format!("hurricane_render_test_{}", std::process::id()));
        let mut cfg = LauncherConfig::load(fake_root, &hw);
        cfg.game_dir = r"C:\Games\HurricaneDemo\game".into();
        cfg.cache_pipelines_mb = 42;
        if cfg.mods.is_empty() {
            cfg.mods.push(ModEntry {
                name: "ExampleMod.asi".into(),
                display_name: "Example Mod".into(),
                path: PathBuf::from("mods/ExampleMod.asi"),
                enabled: true,
                kind: crate::config::ModKind::Native,
                members: Vec::new(),
                required_deps: vec!["vicehook".into()],
                missing_deps: Vec::new(),
                version: Some("v1.0".into()),
                installer_dir: None,
                vise_only: false,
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

        // Verify unified navigation tabs (including Play Hero) and strict vendor isolation on AMD.
        assert_eq!(Tab::visible_tabs(false).len(), 6);
        assert_eq!(Tab::visible_tabs(true).len(), 6);
        assert_eq!(rows_for_tab(Tab::System, &cfg, &hw).len(), 10);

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
            native_dx12: Default::default(),
        };
        let amd_ui = UiState::new(&cfg, &amd_hw);
        assert_eq!(amd_ui.heap_status, HeapStatus::NotNvidia);
        assert_eq!(amd_ui.heap_status.pill_text(amd_hw.vendor), "AMD FSR + ANTI-LAG 2");
        assert!(!amd_ui.status_text.to_ascii_lowercase().contains("nvidia"));

        let mut amd_cfg = cfg.clone();
        amd_cfg.upscaler = "fsr".into();
        amd_cfg.frame_generation = "2x".into();
        for row in rows_for_tab(Tab::System, &amd_cfg, &amd_hw) {
            let blob = format!("{} | {} | {}", row.label, row.desc_title, row.desc_body).to_ascii_lowercase();
            for banned in ["nvidia", "reflex", "dlss", "dlaa", "nvapi", "nv heap", "streamline", "nvenc", "rtx"] {
                assert!(
                    !blob.contains(banned),
                    "AMD System row {:?} leaked '{banned}': {blob}",
                    row.id
                );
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

            // 0. Play Hero Front-End (NVIDIA)
            ui.tab = Tab::Play;
            ui.hover_inspect = None;
            ui.selected_inspect = None;
            ui.play_menu_open = false;
            ui.picker = None;
            ui.update_popup_open = false;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_play.ppm"));

            // 1a. Settings -> Graphics (NVIDIA, Preset Summary Idle View)
            ui.tab = Tab::Settings;
            ui.sub_tab = SettingsSubTab::Graphics;
            ui.hover_inspect = None;
            ui.selected_inspect = None;
            ui.play_menu_open = false;
            ui.picker = None;
            ui.update_popup_open = false;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_settings_nv_idle.ppm"));

            // 1b. Settings -> Graphics (NVIDIA, Hovering Frame Generation + Play Menu)
            ui.hover_inspect = Some(RowId::FrameGeneration);
            ui.selected_inspect = Some(RowId::FrameGeneration);
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_settings_nv.ppm"));

            // 2. Settings -> Display
            ui.sub_tab = SettingsSubTab::Display;
            ui.hover_inspect = Some(RowId::Resolution);
            ui.selected_inspect = Some(RowId::Resolution);
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_display.ppm"));

            // 3. Settings -> Controls
            ui.sub_tab = SettingsSubTab::Controls;
            ui.hover_inspect = Some(RowId::AimSensitivity);
            ui.selected_inspect = Some(RowId::AimSensitivity);
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_controls.ppm"));

            // 3b. Settings -> Advanced (showing moved quick tools)
            ui.sub_tab = SettingsSubTab::Advanced;
            ui.list_scroll = 5;
            ui.hover_inspect = None;
            ui.selected_inspect = None;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_advanced.ppm"));
            ui.list_scroll = 0;

            // 4. Shaders Pre-Loader (Balanced)
            ui.tab = Tab::Shaders;
            ui.hover_inspect = None;
            ui.selected_inspect = None;
            ui.setup_report = crate::setup::PcSetupReport::mock_clean();
            ui.setup_report.shader_dxil_count = 96;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_shaders.ppm"));

            // 5. Saves Tab
            ui.tab = Tab::Saves;
            cfg.xml_clock_status = (Some(60), Some(120));
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_saves.ppm"));

            // 6. System Tab (Health, Runtimes, Updates)
            ui.tab = Tab::System;
            ui.system_sub_tab = SystemSubTab::Health;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_system.ppm"));

            ui.system_sub_tab = SystemSubTab::Runtimes;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_system_runtimes.ppm"));

            ui.system_sub_tab = SystemSubTab::Updates;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_system_updates.ppm"));
            ui.system_sub_tab = SystemSubTab::Health;

            // 6b. Mods Tab (Mod Browser)
            ui.tab = Tab::Mods;
            ui.mod_warning_accepted = true;
            canvas.paint(&cfg, &hw, &ui);
            canvas.write_ppm(&dir.join("launcher_v2_mods.ppm"));
            ui.mod_warning_accepted = false;

            // 7. Settings -> Graphics (AMD RX 9070 XT preview)
            let amd_preview_hw = HardwareInfo {
                gpu_name: "AMD Radeon RX 9070 XT".into(),
                vendor: crate::hw::GpuVendor::Amd,
                device_id: 0,
                vram_mb: 16_384,
                shared_vram_mb: 0,
                cpu_threads: 16,
                ram_gb: 32,
                commit_gb: 64,
                monitor_w: 2560,
                monitor_h: 1440,
            native_dx12: Default::default(),
            };
            let amd_preview_cfg = LauncherConfig::load(std::env::temp_dir().join("hurricane-amd-preview"), &amd_preview_hw);
            let mut amd_ui = UiState::new(&amd_preview_cfg, &amd_preview_hw);
            amd_ui.preview_launch_ready = true;
            amd_ui.tab = Tab::Settings;
            amd_ui.sub_tab = SettingsSubTab::Graphics;
            amd_ui.hover_inspect = Some(RowId::FrameGeneration);
            amd_ui.selected_inspect = Some(RowId::FrameGeneration);
            canvas.paint(&amd_preview_cfg, &amd_preview_hw, &amd_ui);
            canvas.write_ppm(&dir.join("launcher_v2_settings_amd.ppm"));
        }

        // Verify resizing across DPI scales and aspect ratios stays in bounds.
        for &(w, h) in &[(760u32, 480u32), (1180, 720), (1450, 875), (1600, 900)] {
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
            ui.tab = Tab::System;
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
            native_dx12: Default::default(),
        };
        let mut amd_cfg = LauncherConfig::load(std::env::temp_dir().join("hurricane-amd-uq-test"), &amd_hw);
        amd_cfg.resolution = "1920x1080".into();
        let uq_meta = picker_meta(RowId::UpscalerMode, &amd_cfg, &amd_hw).expect("AMD upscaler mode picker");
        assert_eq!(uq_meta.options.len(), 6);
        assert!(uq_meta.options.iter().any(|o| o.label.contains("Native AA") && o.label.contains("1920×1072")));
        assert!(uq_meta.options.iter().any(|o| o.label.contains("Ultra Quality") && o.label.contains("1472×832")));
        assert!(uq_meta.options.iter().any(|o| o.label.contains("Quality") && o.label.contains("1280×720")));

        // Verify System PC Setup checks are strictly vendor-adaptive (zero NVIDIA strings on AMD) and render 10 checks.
        let amd_setup = rows_for_tab_full(
            Tab::System,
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

        let nv_fg_meta = picker_meta(RowId::FrameGeneration, &cfg, &hw).expect("NV FG picker");
        assert_eq!(nv_fg_meta.options.len(), 6);
        assert!(nv_fg_meta.options.iter().any(|o| o.label.contains("5X")));
        assert!(nv_fg_meta.options.iter().any(|o| o.label.contains("6X")));
        let amd_fg_meta = picker_meta(RowId::FrameGeneration, &amd_cfg, &amd_hw).expect("AMD FG picker");
        assert_eq!(amd_fg_meta.options.len(), 6, "AMD + FSR exposes 2X-6X via automatic MVFG handoff");
        assert!(amd_fg_meta.options.iter().any(|o| o.label.contains("3X")));
        let mut amd_xess_cfg = amd_cfg.clone();
        amd_xess_cfg.frame_generator = "xess".into();
        let amd_xess_meta = picker_meta(RowId::FrameGeneration, &amd_xess_cfg, &amd_hw).expect("AMD XeSS FG picker");
        assert_eq!(amd_xess_meta.options.len(), 2, "AMD + XeSS stays capped at 2X/Off");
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
            native_dx12: Default::default(),
        };
        let root = std::env::temp_dir().join(format!("hurricane_pf_ui_test_{}", std::process::id()));
        let cfg = LauncherConfig::load(root, &hw34);
        let mut ui = UiState::new(&cfg, &hw34);
        ui.tab = Tab::System;
        let mut canvas = Canvas::new(1280, 720).expect("canvas");

        // System-managed pagefile with >= 20 GB free OS disk: clean OK, no auto-fix needed.
        ui.setup_report = crate::setup::PcSetupReport::mock_clean();
        ui.setup_report.pagefile_system_managed = true;
        ui.setup_report.os_disk_free_gb = 40;
        let ok_hits = canvas.paint(&cfg, &hw34, &ui);
        assert_eq!(ui.setup_report.pagefile_level(&hw34), crate::setup::CheckLevel::Ok);
        assert!(!ok_hits.iter().any(|h| h.action == Action::FixPagefileAuto));

        // Fixed/capped pagefile below 48 GB: clickable AUTO-FIX action in System tab.
        ui.setup_report.pagefile_system_managed = false;
        let fix_hits = canvas.paint(&cfg, &hw34, &ui);
        assert_eq!(ui.setup_report.pagefile_level(&hw34), crate::setup::CheckLevel::Fix);
        assert!(fix_hits.iter().any(|h| h.action == Action::FixPagefileAuto));

        let setup_rows = rows_for_tab_full(
            Tab::System,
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
    fn v2_tabs_shaders_preloader_mods_and_system_are_wired() {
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
            native_dx12: Default::default(),
        };
        let root = std::env::temp_dir().join(format!("hurricane_mods_ui_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let mut cfg = LauncherConfig::load(root, &hw);
        cfg.mods.push(ModEntry {
            name: "Kerosene.asi".into(),
            display_name: "Kerosene".into(),
            path: PathBuf::from("mods/Kerosene.asi"),
            enabled: true,
            kind: crate::config::ModKind::Native,
            members: Vec::new(),
            required_deps: vec!["vicehook".into()],
            missing_deps: vec!["vicehook".into()],
            version: Some("v0.13.1-alpha".into()),
            installer_dir: None,
            vise_only: false,
        });
        let mut ui = UiState::new(&cfg, &hw);
        let mut canvas = Canvas::new(BASE_W, BASE_H).expect("canvas");

        // 0. Play Hero tab: default landing tab with engine switch, 5 preset tiles, and launch deck
        ui.preview_launch_ready = true;
        assert_eq!(ui.tab, Tab::Play, "launcher must open on the Play Hero front-end");
        let play_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(play_hits.iter().any(|h| h.action == Action::Launch));
        assert!(play_hits.iter().any(|h| h.action == Action::SetEngineMode(crate::config::EngineMode::NativeDx12)));
        assert!(play_hits.iter().any(|h| h.action == Action::SetEngineMode(crate::config::EngineMode::Classic)));
        assert!(play_hits.iter().any(|h| h.action == Action::SetCustomTier(GraphicsPreset::Ultra)));
        assert!(play_hits.iter().any(|h| h.action == Action::ResetRecommendedPreset));

        // 1. Settings -> Graphics: 5 preset cards (Max FPS..PS5 Pro), RT Reflection Tuning & Ultra GI on main Graphics tab, AMD vendor filtering
        ui.tab = Tab::Settings;
        ui.sub_tab = SettingsSubTab::Graphics;
        let gfx_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(gfx_hits.iter().any(|h| h.action == Action::SetCustomTier(GraphicsPreset::Potato)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::SetCustomTier(GraphicsPreset::Low)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::SetCustomTier(GraphicsPreset::Medium)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::SetCustomTier(GraphicsPreset::High)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::SetCustomTier(GraphicsPreset::Ultra)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::CycleSetting(RowId::FrameGeneration, -1)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::CycleSetting(RowId::FrameGeneration, 1)));
        assert!(gfx_hits.iter().any(|h| h.action == Action::CycleSetting(RowId::RtUltra, 1)), "RT Reflection Tuning must be on main Graphics tab");
        assert!(gfx_hits.iter().any(|h| h.action == Action::ToggleSetting(RowId::UltraGi)), "Ultra GI must be on main Graphics tab");
        assert!(!gfx_hits.iter().any(|h| h.action == Action::TogglePlayMenu), "little arrow beside PLAY must be removed");
        assert!(!gfx_hits.iter().any(|h| h.action == Action::OpenSupport), "Fluxer/Discord button must be removed");
        assert!(gfx_hits.iter().any(|h| h.action == Action::ResetSection));
        assert!(!gfx_hits.iter().any(|h| h.action == Action::ToggleSetting(RowId::RayReconstruction)), "AMD must hide Ray Reconstruction");
        assert!(!gfx_hits.iter().any(|h| h.action == Action::CycleSetting(RowId::NvidiaReflex, 1)), "AMD must hide NVIDIA Reflex");
        // Verify AMD + FSR FG stepper cycles through 2x -> 3x -> ... -> 6x -> off (Option A MVFG handoff)
        let mut amd_fg_cfg = cfg.clone();
        amd_fg_cfg.frame_generation = "2x".into();
        apply_row_id_action(RowId::FrameGeneration, 1, &mut amd_fg_cfg, &hw).unwrap();
        assert_eq!(amd_fg_cfg.frame_generation, "3x");
        apply_row_id_action(RowId::FrameGeneration, -1, &mut amd_fg_cfg, &hw).unwrap();
        assert_eq!(amd_fg_cfg.frame_generation, "2x");
        // Verify AMD + XeSS stepper stays strictly 2x / Off
        let mut amd_xess_cfg = cfg.clone();
        amd_xess_cfg.frame_generator = "xess".into();
        amd_xess_cfg.frame_generation = "2x".into();
        apply_row_id_action(RowId::FrameGeneration, 1, &mut amd_xess_cfg, &hw).unwrap();
        assert_eq!(amd_xess_cfg.frame_generation, "off");
        apply_row_id_action(RowId::FrameGeneration, 1, &mut amd_xess_cfg, &hw).unwrap();
        assert_eq!(amd_xess_cfg.frame_generation, "2x");

        // 1b. Settings -> Advanced: Far RT Reflections + quick maintenance tools
        ui.sub_tab = SettingsSubTab::Advanced;
        ui.list_scroll = 12;
        let adv_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(adv_hits.iter().any(|h| h.action == Action::ToggleSetting(RowId::RtFarObjects)));
        assert!(adv_hits.iter().any(|h| h.action == Action::OpenRoot));
        assert!(adv_hits.iter().any(|h| h.action == Action::ViewPlayLog));
        assert!(adv_hits.iter().any(|h| h.action == Action::ResetConsoleDefaults));
        assert!(adv_hits.iter().any(|h| h.action == Action::OpenShaderCacheModal));
        ui.list_scroll = 0;

        // 2. Shaders Pre-Loader tab: Fast / Balanced / Full mode cards + Start + Clear Cache
        ui.tab = Tab::Shaders;
        let sh_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(sh_hits.iter().any(|h| h.action == Action::SelectPrepareMode(crate::shaders::PrepareModeChoice::Fast)));
        assert!(sh_hits.iter().any(|h| h.action == Action::SelectPrepareMode(crate::shaders::PrepareModeChoice::Balanced)));
        assert!(sh_hits.iter().any(|h| h.action == Action::SelectPrepareMode(crate::shaders::PrepareModeChoice::Full)));
        assert!(sh_hits.iter().any(|h| h.action == Action::StartShaderPrep));
        assert!(sh_hits.iter().any(|h| h.action == Action::OpenShaderCacheModal));

        // 3. Saves tab: backup, export, verify settings.xml
        ui.tab = Tab::Saves;
        let save_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(save_hits.iter().any(|h| h.action == Action::BackupSavesNow));
        assert!(save_hits.iter().any(|h| h.action == Action::VerifySettingsXml));

        // 4. Mods safety modal + Mod Browser
        ui.tab = Tab::Mods;
        let warn_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(warn_hits.iter().any(|h| h.action == Action::AcceptModWarning));
        assert!(warn_hits.iter().any(|h| h.action == Action::DeclineModWarning));

        ui.mod_warning_accepted = true;
        let hits = canvas.paint(&cfg, &hw, &ui);
        assert!(hits.iter().any(|h| h.action == Action::InstallModFile));
        assert!(hits.iter().any(|h| h.action == Action::FixMissingModDeps));
        assert!(hits.iter().any(|h| h.action == Action::DisableAllMods));
        assert!(hits.iter().any(|h| h.action == Action::InstallCatalogMod(0)));

        // 5. System tab: RTSS exclude, Auto-repair, Credits, Modals (no Fluxer button)
        ui.tab = Tab::System;
        ui.setup_report = crate::setup::PcSetupReport::mock_clean();
        ui.setup_report.rtss_running = true;
        ui.setup_report.rtss_excluded = false;
        let setup_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(!setup_hits.iter().any(|h| h.action == Action::RestoreTrueKeys));
        assert!(!setup_hits.iter().any(|h| h.action == Action::OpenSupport));
        assert!(setup_hits.iter().any(|h| h.action == Action::RunAutoRepair));

        ui.setup_guide = Some(SetupGuideState {
            row_id: RowId::SetupShaders,
            error_note: Some("Sample failure".into()),
        });
        let g_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(g_hits.iter().any(|h| h.action == Action::CloseSetupGuide));
        ui.setup_guide = None;

        ui.shader_cache_modal_open = true;
        let c_hits = canvas.paint(&cfg, &hw, &ui);
        assert!(c_hits.iter().any(|h| h.action == Action::ClearShaderCache));
        assert!(c_hits.iter().any(|h| h.action == Action::ClearGameAndDriverCache));
        assert!(c_hits.iter().any(|h| h.action == Action::CloseShaderCacheModal));
    }

    #[test]
    fn performance_subtab_gates_admin_diagnostic_rows() {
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
            native_dx12: Default::default(),
        };
        let root = std::env::temp_dir().join(format!("hurricane_admin_rows_test_{}", std::process::id()));
        let mut cfg = LauncherConfig::load(root, &hw);
        cfg.diagnostics_mode = true;
        cfg.dred_mode = true;
        cfg.pgo_gen_mode = true;
        let mut ui = UiState::new(&cfg, &hw);
        ui.tab = Tab::Settings;
        ui.sub_tab = SettingsSubTab::Advanced;
        ui.list_scroll = 15;
        let mut canvas = Canvas::new(BASE_W, 960).expect("tall canvas");
        let hits = canvas.paint(&cfg, &hw, &ui);
        let has_diag = hits.iter().any(|h| h.action == Action::ToggleSetting(RowId::DiagnosticsMode));
        let has_dred = hits.iter().any(|h| h.action == Action::ToggleSetting(RowId::DredMode));
        let has_pgo = hits.iter().any(|h| h.action == Action::ToggleSetting(RowId::PgoGenMode));
        if cfg!(feature = "admin-tools") {
            assert!(has_diag, "admin build must show DiagnosticsMode");
            assert!(has_dred, "admin build must show DredMode");
            assert!(has_pgo, "admin build must show PgoGenMode");
        } else {
            assert!(!has_diag, "public build must hide DiagnosticsMode");
            assert!(!has_dred, "public build must hide DredMode");
            assert!(!has_pgo, "public build must hide PgoGenMode");
        }
    }

    #[test]
    fn resized_window_keeps_every_button_hittable_and_fast() {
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
            native_dx12: Default::default(),
        };
        let root = std::env::temp_dir().join(format!("hurricane_resize_test_{}", std::process::id()));
        let mut cfg = LauncherConfig::load(root, &hw);
        cfg.game_dir = r"C:\Games\HurricaneDemo\game".into();
        let mut ui = UiState::new(&cfg, &hw);
        ui.preview_launch_ready = true;
        for (w, h) in [(760, 480), (1180, 720), (1475, 900), (1920, 1017), (2560, 1369), (1080, 1872)] {
            let t0 = std::time::Instant::now();
            let mut canvas = Canvas::new(w, h).expect("canvas");
            let t1 = std::time::Instant::now();
            let hits = canvas.paint(&cfg, &hw, &ui);
            let t2 = std::time::Instant::now();
            eprintln!(
                "SIZE {w}x{h}: new={:.1}ms paint={:.1}ms hits={}",
                (t1 - t0).as_secs_f64() * 1000.0,
                (t2 - t1).as_secs_f64() * 1000.0,
                hits.len()
            );
            assert!(hits.iter().any(|r| r.action == Action::Launch), "{w}x{h} missing Launch");
            assert!(hits.iter().any(|r| r.action == Action::SelectTab(Tab::Play)), "{w}x{h} missing Play");
            assert!(hits.iter().any(|r| r.action == Action::SelectSubTab(SettingsSubTab::Graphics)), "{w}x{h} missing Graphics");
            assert!(hits.iter().any(|r| r.action == Action::SelectSubTab(SettingsSubTab::Advanced)), "{w}x{h} missing Advanced");
            assert!(hits.iter().any(|r| r.action == Action::SelectTab(Tab::Shaders)), "{w}x{h} missing Shaders");
            assert!(hits.iter().any(|r| r.action == Action::SelectTab(Tab::Mods)), "{w}x{h} missing Mods & System");
            for hr in &hits {
                assert!(hr.x1 > hr.x0 && hr.y1 > hr.y0, "{w}x{h} invalid hit {hr:?}");
                assert!(hr.x0 >= -5.0 && hr.x1 <= w as f32 + 5.0 && hr.y0 >= -5.0 && hr.y1 <= h as f32 + 5.0, "{w}x{h} out-of-bounds hit {hr:?}");
            }
            if let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") {
                canvas.write_ppm(&std::path::Path::new(&dir).join(format!("resize_{w}x{h}.ppm")));
            }
        }
    }
}
