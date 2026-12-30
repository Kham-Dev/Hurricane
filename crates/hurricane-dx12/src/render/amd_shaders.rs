//! AMD-native runtime shader translation (`larp-shader`) with persistent on-disk caching.
//!
//! `render.pack` ships NVIDIA/Wave32-compiled DXIL (built with `host_is_amd = false`), which lacks
//! AMD-mandatory lowering passes (`LARP_HEAP_FIRST_LANE`, `SLOT_STRIDE_CBV` guard, `LARP_COHERENT_VIEWS`,
//! `LARP_PLAIN_INTS`, `LARP_BVH_FENCES`, RDNA 2 kill-guard, and native Wave64 compute lowering).
//! Running those NVIDIA-only shaders on AMD GPUs causes immediate `DXGI_ERROR_DEVICE_HUNG`
//! (`0x887A0006`) faults on RDNA 2 and driver compiler hangs/crashes on RDNA 2/3/4.
//!
//! On AMD GPUs, every non-replacement console shader is translated directly from the engine's raw
//! console bytecode using `larp-shader` configured for the active AMD family (RDNA 2 / RDNA 3 /
//! RDNA 4) and cached under `cache/shaders-amd/<profile>-<sources_digest>/`. The 110 hand-written
//! HLSL replacement shaders in `shaders/replace/*.hlsl` (BVH traversal, shadow rays, sky, etc.)
//! remain on `own.rs` / `render.pack`, matching Classic Core behavior.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock, Weak};
use std::thread::JoinHandle;

use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use larp_shader::{HwStage, RootType};
use larp_shader::emit::{self, HostShader};

use super::bindings::Bindings;
use super::desc::Stage;
use super::pack::{Code, Program};
use super::{created, values, views};

/// On-disk cache magic for single-stage AMD-native translated shaders (`VSH5` + DXIL + BLAKE3).
const SHADER_MAGIC: &[u8; 5] = b"AMDS1";
/// On-disk cache magic for AMD-native linked mesh+pixel shader pairs (`mesh_dxil` + `pixel_dxil` + BLAKE3).
const LINKED_MAGIC: &[u8; 5] = b"AMDL1";
const VSH5_MAGIC: &[u8; 4] = b"VSH5";
const DIGEST_LEN: usize = 32;
const MAX_WARN_LOGS: u32 = 32;

const HW_STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

/// Sorted hashes of all 110 hand-written HLSL replacement shaders in `shaders/replace/*.hlsl`.
/// These replace console HW-BVH / shadow / decal / sky shaders that `larp-shader` does not
/// translate from console ISA; they stay on `own.rs` / `render.pack` on all vendors.
const KEEP_PACK_OR_OWN: &[u64] = &[
    0x002e_93a6_cc2a_a355,
    0x0273_7aba_304c_298a,
    0x07c9_3bfb_77fe_cebb,
    0x07fb_4c72_3c42_41ed,
    0x0873_f80d_d84a_3c5c,
    0x08e5_0a38_1bf0_a55d,
    0x0908_c3a8_5098_c08c,
    0x0aa7_9340_9479_4dbf,
    0x0e64_f14f_ae06_0d04,
    0x0f93_82de_7390_1605,
    0x0fa0_a1fc_b90a_8d21,
    0x1250_dc06_56b3_c091,
    0x1369_8681_2880_cead,
    0x1782_9ac7_1aab_4e8d,
    0x191e_caed_66ee_a3b1,
    0x1aa2_47ed_3653_b616,
    0x1d7b_3021_7b39_5cd8,
    0x1f1f_bd86_759b_3da2,
    0x2219_25bf_9ed4_e06e,
    0x22f3_f0f7_4693_bff9,
    0x23f7_0fe3_8637_57dc,
    0x2561_af95_77c4_7289,
    0x25eb_c920_75b6_2822,
    0x2d0c_ace6_5bc0_5bb2,
    0x2dc3_64df_5d32_78b8,
    0x306e_8053_bb5c_7b83,
    0x32ed_072b_9f84_5048,
    0x34fb_51b8_a031_2e82,
    0x3592_426e_3e91_42d8,
    0x36f0_4a4e_d0ad_1d9b,
    0x381e_f164_94cc_782d,
    0x3adb_6fc8_6da1_1a5b,
    0x3d12_1c93_c7f9_a057,
    0x41d9_4341_5588_0e8a,
    0x43ce_3255_529b_200a,
    0x43e2_4028_d4a1_faef,
    0x43fc_2af1_f709_20f1,
    0x456f_02b5_2910_aabc,
    0x47c4_6db3_87f3_0d7e,
    0x4e81_6e1e_f600_ddcf,
    0x51ad_a146_938b_49a2,
    0x534b_3645_dd34_4ab2,
    0x559d_9f01_84e1_5fe3,
    0x5bd9_5fde_c765_c0d6,
    0x5f13_c955_0dc4_ab39,
    0x645f_9200_02a6_a43f,
    0x64ea_0f34_28db_6a24,
    0x6539_386a_badf_88c7,
    0x6697_dff1_5287_e544,
    0x6871_d6e4_b3ac_9a10,
    0x693d_1d78_7d4a_22eb,
    0x6d7f_e774_5ab9_c6d8,
    0x6f22_5b64_1c5b_0708,
    0x72c7_39b6_1097_456d,
    0x7c14_19b5_888b_6d38,
    0x7c64_9c42_2f62_08e4,
    0x7ec1_22fc_9eed_f367,
    0x8137_8347_8ebb_80e6,
    0x8816_46f6_29ed_5b13,
    0x8e5d_070d_8d47_93ea,
    0x926c_46ba_b3b8_6bd6,
    0x940c_2635_dc13_12f4,
    0x96cc_b14e_f981_fd85,
    0x9701_445d_b7a7_e2f9,
    0x9ac4_b1d1_24bf_5473,
    0x9ad3_5778_22ed_8af2,
    0xa101_79ab_7eda_0dc3,
    0xa1b2_0bc4_7e3c_9597,
    0xa1bf_269d_5b19_f025,
    0xa25e_d0e3_d4d5_21ba,
    0xa41f_0b55_3a07_e79d,
    0xa74a_0746_279f_960d,
    0xa96b_b7e1_9625_fc8d,
    0xaeb9_3e08_8825_0bd3,
    0xafee_a48b_bb99_13ad,
    0xb0f7_1128_0e29_8008,
    0xb131_7a69_b110_72be,
    0xb1e1_f8b5_8b12_a8bb,
    0xb1eb_5db3_61c1_0621,
    0xb58e_b3ca_6ee4_6427,
    0xb8f3_f797_9d6b_bc50,
    0xb968_8048_2a17_f632,
    0xbe1e_7049_f0bd_75d0,
    0xbe59_cd59_3738_e557,
    0xc078_2359_1d4c_66c0,
    0xc2d3_fdef_fa83_9418,
    0xc3f6_5a5e_b6b8_cbb3,
    0xc418_3d3c_bee2_8e8e,
    0xc446_97c4_f620_d86e,
    0xca91_c139_2fd0_98a4,
    0xcaf9_6a32_2914_5fa6,
    0xd3c3_3084_7c59_7f3c,
    0xd4f7_cbbb_f181_e452,
    0xd50c_03da_6d93_5d87,
    0xd5f6_125b_5272_3fc9,
    0xd723_97c7_9be4_bd1a,
    0xdbdb_f362_9872_7135,
    0xe4a9_f58e_3acf_cf7b,
    0xe732_a8b4_bea4_c0dd,
    0xe8c9_6235_8d86_2e3f,
    0xe9c3_9e7e_fe3c_508d,
    0xeae3_498e_6553_afa8,
    0xecbd_c68c_0c21_db6f,
    0xf0c9_1b4d_2578_f5bf,
    0xf22a_76fc_b967_ee59,
    0xf607_780a_a8e5_02d0,
    0xf656_e96a_62bb_116b,
    0xf76a_be01_1ea6_78b3,
    0xf841_ad74_ec6e_7367,
    0xfb51_5ca9_5d69_4c18,
    0xffd9_788b_a9fe_c033,
];

/// Whether AMD-native shader translation is enabled for this run.
/// Default ON on AMD GPUs (`LARP_AMD_NATIVE_SHADERS=0` disables it).
pub(super) fn enabled() -> bool {
    match std::env::var("LARP_AMD_NATIVE_SHADERS").ok().as_deref().map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => super::card::is_amd(),
    }
}

/// Configures `larp-shader` global host state for the active AMD GPU before any shader translation.
pub(super) fn configure_host(vendor_id: u32, device_id: u32, rdna2: bool, wave64: bool) {
    let rdna3 = super::card::is_rdna3_device(vendor_id, device_id);
    emit::set_host_nvidia(false);
    emit::set_host_amd(true);
    emit::set_host_rdna2(rdna2);
    emit::set_host_rdna3(rdna3);
    let rx9000 = emit::set_host_rx_9000(vendor_id, device_id);
    emit::set_host_max_wave(if wave64 { 64 } else { 32 });
    emit::set_view_heap_limit(views::SLOTS - 1);
    emit::set_view_title_limit(views::TITLE);
    let join_edges = match std::env::var("LARP_JOIN_EDGES").ok().as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => true,
    };
    let kill_exclusions: &'static [u64] = if !rdna2 { &[0xc5d4_ff74_b695_d1f2] } else { &[] };
    emit::set_translator_facts(emit::TranslatorFacts {
        wine: false,
        join_edges,
        loop_exit: std::env::var("LARP_LOOP_EXIT").ok().as_deref().map(str::trim) == Some("1"),
        uniform_first_lane: std::env::var("LARP_UNIFORM_FIRST_LANE").ok().as_deref().map(str::trim) == Some("1"),
        kill_exclusions,
        promoted_cbv_shift: false,
    });
    tracing::info!(
        device_id = format_args!("{device_id:#06x}"),
        rdna2,
        rdna3,
        rx9000,
        wave64,
        join_edges,
        helper_at_entry = emit::helper_at_entry_enabled(),
        heap_first_lane = emit::heap_first_lane_enabled(),
        coherent_views = emit::coherent_views_enabled(),
        bvh_fences = emit::bvh_fences_enabled(),
        "PC renderer: AMD-native shader translator configured (larp-shader)"
    );
}

/// Whether `hash` is a hand-written HLSL replacement that must stay on `own.rs` / `render.pack`.
#[inline]
pub(super) fn keep_pack_or_own(hash: u64) -> bool {
    KEEP_PACK_OR_OWN.binary_search(&hash).is_ok()
}

/// Whether `(hash, stage)` should skip runtime `larp-shader` translation on AMD and use
/// `own.rs` / `render.pack` (either a hand-written HLSL replacement or an active AMD-native
/// built-in override such as `bad01f53f53248e5`, RDNA 2 `3e28ebd6128bd351`, or Wave64 `be6c`/`922e`).
#[inline]
pub(super) fn skip_amd_translation(hash: u64, stage: Stage) -> bool {
    keep_pack_or_own(hash) || super::own::has_amd_override(hash, stage)
}

/// Result of querying [`AmdShaders::lookup`] for one shader.
pub(super) enum AmdLookup {
    /// Hand-written replacement (`shaders/replace/*.hlsl`): use `own.rs` / `render.pack`.
    Skip,
    /// AMD-native DXIL + validated bindings ready (from memory, disk cache, or live translation).
    Hit(Program),
    /// Non-replacement shader not cached on disk yet and raw console bytecode has not been
    /// delivered by the engine yet (e.g. startup `ahead` pre-warm): do NOT fall back to NVIDIA pack.
    Deferred,
    /// Translation or binding conversion failed: fall back safely to `own.rs` / `render.pack`.
    Fallback,
}

type Flight = Arc<(Mutex<bool>, Condvar)>;

#[derive(Default)]
struct PreQueue {
    queue: VecDeque<(Stage, u64)>,
    seen: HashSet<(Stage, u64)>,
    stop: bool,
}

struct FlightGuard<'a> {
    map: &'a Mutex<HashMap<(Stage, u64), Flight>>,
    key: (Stage, u64),
    flight: Flight,
}

impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        self.map.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.key);
        let mut done = self.flight.0.lock().unwrap_or_else(PoisonError::into_inner);
        *done = true;
        self.flight.1.notify_all();
    }
}

pub(super) struct AmdShaders {
    weak: Weak<Self>,
    cache_dir: PathBuf,
    raw: RwLock<HashMap<(Stage, u64), Arc<[u8]>>>,
    translated: RwLock<HashMap<(Stage, u64), Option<Arc<Program>>>>,
    in_flight: Mutex<HashMap<(Stage, u64), Flight>>,
    linked: RwLock<HashMap<(u64, u64, Stage), Option<(Code, Code)>>>,
    pre_enabled: bool,
    pre_started: AtomicBool,
    pre_state: Arc<(Mutex<PreQueue>, Condvar)>,
    pre_workers: Mutex<Vec<JoinHandle<()>>>,
    disk_hits: AtomicU64,
    translated_count: AtomicU64,
    linked_count: AtomicU64,
    fallbacks: AtomicU64,
    warn_count: AtomicU32,
}

impl Drop for AmdShaders {
    fn drop(&mut self) {
        {
            let mut q = self.pre_state.0.lock().unwrap_or_else(PoisonError::into_inner);
            q.stop = true;
        }
        self.pre_state.1.notify_all();
        let me = std::thread::current().id();
        let workers = std::mem::take(&mut *self.pre_workers.lock().unwrap_or_else(PoisonError::into_inner));
        for handle in workers {
            if handle.thread().id() != me {
                let _ = handle.join();
            }
        }
    }
}

fn pretranslate_enabled() -> bool {
    !std::env::var("LARP_AMD_PRETRANSLATE")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn pretranslate_worker_count() -> usize {
    let lps = std::thread::available_parallelism().map_or(8, usize::from);
    (lps / 8).clamp(1, 2)
}

impl AmdShaders {
    fn cache_dir_for(cache_root: &Path, rdna2: bool, rx9000: bool, wave64: bool) -> PathBuf {
        let family = if rdna2 {
            "rdna2"
        } else if rx9000 {
            "rdna4"
        } else {
            "rdna3"
        };
        let wave = if wave64 { "w64" } else { "w32" };
        let digest_short = emit::key::SOURCES_DIGEST.get(..12).unwrap_or(emit::key::SOURCES_DIGEST);
        let opt = emit::shader_opt();
        cache_root.join(format!("{family}-{wave}-o{opt:x}-v2-{digest_short}"))
    }

    /// Counts cached AMD-native `.amds1` / `.amdl1` files and total bytes for the active GPU profile.
    /// Folded into `prepare::Ready` on AMD so partial caches from earlier runs never poison `ready-*.bin`
    /// and newly translated shaders automatically trigger out-of-process pre-compilation on next launch.
    pub(super) fn cache_fingerprint(cache_root: &Path, rdna2: bool, rx9000: bool, wave64: bool) -> Option<(u64, u64)> {
        let dir = Self::cache_dir_for(cache_root, rdna2, rx9000, wave64);
        let rd = std::fs::read_dir(&dir).ok()?;
        let (mut count, mut bytes) = (0u64, 0u64);
        for entry in rd.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("amds1") || ext.eq_ignore_ascii_case("amdl1"))
            {
                count += 1;
                bytes = bytes.saturating_add(entry.metadata().map_or(0, |m| m.len()));
            }
        }
        Some((count, bytes))
    }

    /// Creates an AMD-native shader translator backed by `<cache_root>/<profile>-<digest>`.
    pub(super) fn new(cache_root: &Path, rdna2: bool, rx9000: bool, wave64: bool) -> Arc<Self> {
        let cache_dir = Self::cache_dir_for(cache_root, rdna2, rx9000, wave64);
        let _ = std::fs::create_dir_all(&cache_dir);
        let pre_enabled = pretranslate_enabled();
        tracing::info!(dir = %cache_dir.display(), pre_enabled, "PC renderer: AMD-native shader cache active");
        Arc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            cache_dir,
            raw: RwLock::default(),
            translated: RwLock::default(),
            in_flight: Mutex::default(),
            linked: RwLock::default(),
            pre_enabled,
            pre_started: AtomicBool::new(false),
            pre_state: Arc::new((Mutex::default(), Condvar::new())),
            pre_workers: Mutex::default(),
            disk_hits: AtomicU64::new(0),
            translated_count: AtomicU64::new(0),
            linked_count: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
            warn_count: AtomicU32::new(0),
        })
    }

    /// Spawns low-priority background pre-translator threads once on the first uncached shader.
    fn ensure_pre_workers(&self) {
        if self.pre_started.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let count = pretranslate_worker_count();
        let mut workers = self.pre_workers.lock().unwrap_or_else(PoisonError::into_inner);
        for i in 0..count {
            let weak = self.weak.clone();
            let state = self.pre_state.clone();
            if let Ok(handle) = std::thread::Builder::new().name(format!("amd-pre-{i}")).spawn(move || {
                // SAFETY: lowering this worker thread's own priority so gameplay threads always preempt it.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
                loop {
                    let item = {
                        let mut q = state.0.lock().unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if q.stop {
                                return;
                            }
                            if let Some(item) = q.queue.pop_front() {
                                break item;
                            }
                            q = state.1.wait(q).unwrap_or_else(PoisonError::into_inner);
                        }
                    };
                    let Some(this) = weak.upgrade() else {
                        return;
                    };
                    let (stage, hash) = item;
                    let _ = this.lookup(hash, stage);
                }
            }) {
                workers.push(handle);
            }
        }
    }

    /// Records raw console bytecode when the engine creates a pipeline and queues background
    /// pre-translation / cache warm-up so later draw calls find the shader already in RAM.
    pub(super) fn record_raw(&self, stage_num: u8, hash: u64, code: &[u8]) {
        if code.is_empty() || keep_pack_or_own(hash) {
            return;
        }
        let Some(stage) = created::stage(stage_num) else {
            return;
        };
        let key = (stage, hash);
        if self.raw.read().unwrap_or_else(|e| e.into_inner()).contains_key(&key) {
            return;
        }
        self.raw.write().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert_with(|| Arc::from(code));
        if self.pre_enabled
            && !skip_amd_translation(hash, stage)
            && !self.translated.read().unwrap_or_else(|e| e.into_inner()).contains_key(&key)
        {
            self.ensure_pre_workers();
            let mut q = self.pre_state.0.lock().unwrap_or_else(PoisonError::into_inner);
            if !q.stop && q.seen.insert(key) {
                q.queue.push_back(key);
                drop(q);
                self.pre_state.1.notify_one();
            }
        }
    }

    /// Returns true if `(hash, stage)` is already resolved in RAM (replacement/AMD own override or
    /// already cached in `self.translated`), so calling `lookup()` will do zero disk I/O or translation.
    pub(super) fn is_in_memory(&self, hash: u64, stage: Stage) -> bool {
        if skip_amd_translation(hash, stage) {
            return true;
        }
        self.translated.read().unwrap_or_else(|e| e.into_inner()).contains_key(&(stage, hash))
    }

    /// Returns true if `(hash, stage)` can be served right now without stalling on unreceived raw bytecode
    /// (i.e. it is a replacement/AMD own override, already in memory, already in `raw`, or already cached on disk).
    pub(super) fn is_ready(&self, hash: u64, stage: Stage) -> bool {
        if skip_amd_translation(hash, stage) {
            return true;
        }
        if self.translated.read().unwrap_or_else(|e| e.into_inner()).contains_key(&(stage, hash)) {
            return true;
        }
        let raw_stage = if stage == Stage::Quad { Stage::Pixel } else { stage };
        if self.raw.read().unwrap_or_else(|e| e.into_inner()).contains_key(&(raw_stage, hash)) {
            return true;
        }
        self.shader_cache_path(hash, stage).is_file()
    }

    /// Returns true if an oversized mesh+pixel pair (`joined::forms(mesh_hash)`) can be linked
    /// natively on AMD right now (already in memory, `.amdl1` cached on disk, or both raw shaders
    /// already received from the engine). Prevents `prepare::before_play()` and startup `ahead`
    /// from ever falling back to NVIDIA `pack.joined()` DXIL.
    pub(super) fn is_link_ready(&self, mesh_hash: u64, pixel_hash: u64, pixel_stage: Stage) -> bool {
        let key = (mesh_hash, pixel_hash, pixel_stage);
        if self.linked.read().unwrap_or_else(|e| e.into_inner()).contains_key(&key) {
            return true;
        }
        if self.linked_cache_path(mesh_hash, pixel_hash, pixel_stage).is_file() {
            return true;
        }
        let raw = self.raw.read().unwrap_or_else(|e| e.into_inner());
        raw.contains_key(&(Stage::Mesh, mesh_hash)) && raw.contains_key(&(Stage::Pixel, pixel_hash))
    }

    /// Looks up or translates `(hash, stage)` into AMD-native DXIL + validated [`Bindings`].
    /// Concurrent callers for the same `(stage, hash)` share a single translation via `in_flight`.
    pub(super) fn lookup(&self, hash: u64, stage: Stage) -> AmdLookup {
        if skip_amd_translation(hash, stage) {
            return AmdLookup::Skip;
        }
        let key = (stage, hash);
        loop {
            if let Some(cached) = self.translated.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
                return match cached {
                    Some(p) => AmdLookup::Hit((**p).clone()),
                    None => AmdLookup::Fallback,
                };
            }

            let waiter = {
                let mut flights = self.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(existing) = flights.get(&key) {
                    Some(existing.clone())
                } else {
                    // Re-check translated under `in_flight` lock so a leader that finished right before
                    // we locked `in_flight` cannot cause a redundant translation.
                    if let Some(cached) = self.translated.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
                        return match cached {
                            Some(p) => AmdLookup::Hit((**p).clone()),
                            None => AmdLookup::Fallback,
                        };
                    }
                    let flight = Arc::new((Mutex::new(false), Condvar::new()));
                    flights.insert(key, flight.clone());
                    drop(flights);
                    let _guard = FlightGuard { map: &self.in_flight, key, flight };

                    let path = self.shader_cache_path(hash, stage);
                    if let Some(prog) = read_shader_cache(&path, stage) {
                        self.disk_hits.fetch_add(1, Relaxed);
                        let arc = Arc::new(prog.clone());
                        self.translated.write().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert(Some(arc));
                        return AmdLookup::Hit(prog);
                    }

                    let raw_stage = if stage == Stage::Quad { Stage::Pixel } else { stage };
                    let Some(raw) = self.raw.read().unwrap_or_else(|e| e.into_inner()).get(&(raw_stage, hash)).cloned() else {
                        return AmdLookup::Deferred;
                    };

                    return match translate_one(&raw, stage, hash) {
                        Ok((vsh5, prog)) => {
                            write_shader_cache(&path, &vsh5, &prog.code);
                            let count = self.translated_count.fetch_add(1, Relaxed) + 1;
                            if count == 1 || count.is_multiple_of(500) {
                                tracing::info!(
                                    translated = count,
                                    disk_hits = self.disk_hits.load(Relaxed),
                                    fallbacks = self.fallbacks.load(Relaxed),
                                    "PC renderer: AMD-native shader translation progress"
                                );
                            }
                            let arc = Arc::new(prog.clone());
                            self.translated.write().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert(Some(arc));
                            AmdLookup::Hit(prog)
                        }
                        Err(why) => {
                            self.fallbacks.fetch_add(1, Relaxed);
                            if self.warn_count.fetch_add(1, Relaxed) < MAX_WARN_LOGS {
                                tracing::warn!(
                                    hash = format_args!("{hash:016x}"),
                                    stage = ?stage,
                                    why,
                                    "PC renderer: AMD-native translation fell back to pack"
                                );
                            }
                            self.translated.write().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert(None);
                            AmdLookup::Fallback
                        }
                    };
                }
            };

            if let Some(flight) = waiter {
                let mut done = flight.0.lock().unwrap_or_else(PoisonError::into_inner);
                while !*done {
                    done = flight.1.wait(done).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    /// Links an oversized AMD-native mesh+pixel pair (`values::misfit` fallback) directly from
    /// raw console bytecode so even joined mesh+pixel pairs stay 100% AMD-native.
    pub(super) fn link_mesh_pixel(
        &self,
        mesh_hash: u64,
        mesh_code: &[u8],
        pixel_hash: u64,
        pixel_stage: Stage,
    ) -> Option<(Code, Code)> {
        let key = (mesh_hash, pixel_hash, pixel_stage);
        if let Some(cached) = self.linked.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return cached.clone();
        }
        let path = self.linked_cache_path(mesh_hash, pixel_hash, pixel_stage);
        if let Some(pair) = read_linked_cache(&path) {
            self.linked.write().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert_with(|| Some(pair.clone()));
            return Some(pair);
        }
        let (raw_mesh, raw_pixel) = {
            let raw = self.raw.read().unwrap_or_else(|e| e.into_inner());
            (raw.get(&(Stage::Mesh, mesh_hash)).cloned()?, raw.get(&(Stage::Pixel, pixel_hash)).cloned()?)
        };
        let quad = pixel_stage == Stage::Quad;
        let linked = emit::with_wide_tiles_disabled(|| -> Result<Option<(Vec<u8>, Vec<u8>)>, String> {
            let px = emit::link_pixel(&raw_pixel, quad, false).map_err(|e| format!("link_pixel: {e}"))?;
            let Some(ms) = emit::link_mesh(&raw_mesh, mesh_code, &px.dxil, false).map_err(|e| format!("link_mesh: {e}"))? else {
                return Ok(None);
            };
            let handed = values::handed_on(&ms.dxil)?;
            let taken = values::taken(&px.dxil)?;
            if let Some(why) = values::misfit(&handed, &taken, true) {
                return Err(format!("linked mesh/pixel signature mismatch: {why}"));
            }
            Ok(Some((ms.dxil, px.dxil)))
        });
        match linked {
            Ok(Some((ms_dxil, px_dxil))) => {
                write_linked_cache(&path, &ms_dxil, &px_dxil);
                self.linked_count.fetch_add(1, Relaxed);
                let pair = (Code::owned(ms_dxil), Code::owned(px_dxil));
                self.linked.write().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert_with(|| Some(pair.clone()));
                Some(pair)
            }
            Ok(None) => {
                self.linked.write().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert(None);
                None
            }
            Err(why) => {
                if self.warn_count.fetch_add(1, Relaxed) < MAX_WARN_LOGS {
                    tracing::warn!(
                        mesh = format_args!("{mesh_hash:016x}"),
                        pixel = format_args!("{pixel_hash:016x}"),
                        why,
                        "PC renderer: AMD-native mesh/pixel link fell back to pack"
                    );
                }
                self.linked.write().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert(None);
                None
            }
        }
    }

    fn shader_cache_path(&self, hash: u64, stage: Stage) -> PathBuf {
        let tag = match stage {
            Stage::Quad => "qps",
            Stage::Vertex => "vs",
            Stage::Pixel => "ps",
            Stage::Compute => "cs",
            Stage::Mesh => "ms",
        };
        self.cache_dir.join(format!("{hash:016x}.{tag}.amds1"))
    }

    fn linked_cache_path(&self, mesh_hash: u64, pixel_hash: u64, pixel_stage: Stage) -> PathBuf {
        let tag = if pixel_stage == Stage::Quad { "qps" } else { "ps" };
        self.cache_dir.join(format!("{mesh_hash:016x}_{pixel_hash:016x}.{tag}.amdl1"))
    }
}

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

/// Encodes a [`HostShader`]'s ABI metadata into the canonical `VSH5` format expected by
/// [`Bindings::read`] (`dxil` length = 0, `root_indexed_views` length = 0, followed by a 32-byte
/// BLAKE3 digest).
pub(super) fn encode_vsh5(s: &HostShader) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(VSH5_MAGIC);
    let word = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());

    let stage = HW_STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    // Bindings::read enforces empty code inside binding payload; DXIL travels alongside it.
    word(&mut out, 0);

    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }

    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }

    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        for val in [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ] {
            word(&mut out, val);
        }
    }

    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend_from_slice(slots);
    }

    // `root_indexed_views` is Classic Core's descriptor-sync hint only; DXIL does not read it,
    // and Native DX12 syncs every descriptor directly in `Views`.
    word(&mut out, 0);

    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }

    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }

    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for val in [u32::from(slot), dword, end, computed] {
            word(&mut out, val);
        }
    }

    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }

    word(&mut out, s.promoted_cbvs.len() as u32);
    for &(b_reg, slot, entry) in &s.promoted_cbvs {
        word(&mut out, u32::from(b_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }

    word(&mut out, s.promoted_srvs.len() as u32);
    for &(t_reg, slot, entry, max_bytes) in &s.promoted_srvs {
        word(&mut out, u32::from(t_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
        word(&mut out, max_bytes);
    }

    word(&mut out, s.promoted_table_srvs.len() as u32);
    for &(t_reg, slot, entry, shape) in &s.promoted_table_srvs {
        word(&mut out, u32::from(t_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
        word(&mut out, u32::from(shape));
    }

    word(&mut out, u32::from(s.promoted_bundle));

    word(&mut out, s.promoted_samplers.len() as u32);
    for &(s_reg, slot, first, count) in &s.promoted_samplers {
        word(&mut out, u32::from(s_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, first);
        word(&mut out, u32::from(count));
    }

    word(&mut out, s.promoted_table_uavs.len() as u32);
    for &(u_reg, slot, entry, shape) in &s.promoted_table_uavs {
        word(&mut out, u32::from(u_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
        word(&mut out, u32::from(shape));
    }

    word(&mut out, u32::from(s.packed_shifts));
    word(&mut out, u32::from(s.raw_uav_shift_base));

    let digest = blake3::hash(&out);
    out.extend_from_slice(digest.as_bytes());
    out
}

/// Shaders whose promoted CBVs can read unbounded/computed offsets across draws (sun-tile lighting)
/// and must be translated with CBV promotion disabled.
const NO_PROMOTE_CBVS: &[u64] = &[0x2f03_a2df_1050_3cef, 0x9991_e29f_eaa2_6e3e];

fn unbounded_promoted_cbv(host: &HostShader) -> bool {
    host.promoted_cbvs.iter().any(|&(_, slot, entry)| {
        host.constant_reads
            .iter()
            .any(|&(r_slot, r_entry, end, computed)| r_slot == slot && r_entry == entry && (computed > 0 || end > 65536))
    })
}

fn translate_stage(raw: &[u8], stage: Stage, promote_cbvs: bool) -> Result<HostShader, String> {
    let run = || {
        emit::with_wide_tiles_disabled(|| {
            if stage == Stage::Quad {
                emit::translate_quad_masked(raw)
            } else {
                emit::translate(raw)
            }
        })
    };
    if promote_cbvs {
        run()
    } else {
        emit::with_promote_cbvs_disabled(run)
    }
    .map_err(|e| e.to_string())
}

fn translate_one(raw: &[u8], stage: Stage, hash: u64) -> Result<(Vec<u8>, Program), String> {
    let force_no_promote = NO_PROMOTE_CBVS.contains(&hash);
    let mut host = translate_stage(raw, stage, !force_no_promote)?;
    if !force_no_promote && unbounded_promoted_cbv(&host) {
        host = translate_stage(raw, stage, false)?;
    }
    let vsh5 = encode_vsh5(&host);
    let bindings = Bindings::read(&vsh5)?;
    let expected = if stage == Stage::Quad { Stage::Pixel } else { stage };
    if bindings.stage != expected {
        return Err(format!("translated stage {:?} != expected {:?}", bindings.stage, expected));
    }
    if host.dxil.len() < 32 || !host.dxil.starts_with(b"DXBC") {
        return Err("translated container missing DXBC header".to_owned());
    }
    Ok((vsh5, Program { code: Code::owned(host.dxil), bindings: Arc::new(bindings) }))
}

fn read_shader_cache(path: &Path, stage: Stage) -> Option<Program> {
    let data = std::fs::read(path).ok()?;
    let body = data.strip_prefix(SHADER_MAGIC)?;
    let payload_len = body.len().checked_sub(DIGEST_LEN)?;
    let (payload, tail) = body.split_at(payload_len);
    if blake3::hash(&data[..SHADER_MAGIC.len() + payload_len]).as_bytes() != tail {
        return None;
    }
    let vsh5_len = u32::from_le_bytes(payload.get(0..4)?.try_into().ok()?) as usize;
    let vsh5 = payload.get(4..4 + vsh5_len)?;
    let dxil_off = 4 + vsh5_len;
    let dxil_len = u32::from_le_bytes(payload.get(dxil_off..dxil_off + 4)?.try_into().ok()?) as usize;
    let dxil = payload.get(dxil_off + 4..dxil_off + 4 + dxil_len)?;
    if dxil_off + 4 + dxil_len != payload.len() || !dxil.starts_with(b"DXBC") {
        return None;
    }
    let bindings = Bindings::read(vsh5).ok()?;
    let expected = if stage == Stage::Quad { Stage::Pixel } else { stage };
    if bindings.stage != expected {
        return None;
    }
    Some(Program { code: Code::owned(dxil.to_vec()), bindings: Arc::new(bindings) })
}

fn write_shader_cache(path: &Path, vsh5: &[u8], dxil: &[u8]) {
    let mut buf = Vec::with_capacity(SHADER_MAGIC.len() + 8 + vsh5.len() + dxil.len() + DIGEST_LEN);
    buf.extend_from_slice(SHADER_MAGIC);
    buf.extend_from_slice(&(vsh5.len() as u32).to_le_bytes());
    buf.extend_from_slice(vsh5);
    buf.extend_from_slice(&(dxil.len() as u32).to_le_bytes());
    buf.extend_from_slice(dxil);
    let digest = blake3::hash(&buf);
    buf.extend_from_slice(digest.as_bytes());
    atomic_write(path, &buf);
}

fn read_linked_cache(path: &Path) -> Option<(Code, Code)> {
    let data = std::fs::read(path).ok()?;
    let body = data.strip_prefix(LINKED_MAGIC)?;
    let payload_len = body.len().checked_sub(DIGEST_LEN)?;
    let (payload, tail) = body.split_at(payload_len);
    if blake3::hash(&data[..LINKED_MAGIC.len() + payload_len]).as_bytes() != tail {
        return None;
    }
    let ms_len = u32::from_le_bytes(payload.get(0..4)?.try_into().ok()?) as usize;
    let ms = payload.get(4..4 + ms_len)?;
    let px_off = 4 + ms_len;
    let px_len = u32::from_le_bytes(payload.get(px_off..px_off + 4)?.try_into().ok()?) as usize;
    let px = payload.get(px_off + 4..px_off + 4 + px_len)?;
    if px_off + 4 + px_len != payload.len() || !ms.starts_with(b"DXBC") || !px.starts_with(b"DXBC") {
        return None;
    }
    Some((Code::owned(ms.to_vec()), Code::owned(px.to_vec())))
}

fn write_linked_cache(path: &Path, ms_dxil: &[u8], px_dxil: &[u8]) {
    let mut buf = Vec::with_capacity(LINKED_MAGIC.len() + 8 + ms_dxil.len() + px_dxil.len() + DIGEST_LEN);
    buf.extend_from_slice(LINKED_MAGIC);
    buf.extend_from_slice(&(ms_dxil.len() as u32).to_le_bytes());
    buf.extend_from_slice(ms_dxil);
    buf.extend_from_slice(&(px_dxil.len() as u32).to_le_bytes());
    buf.extend_from_slice(px_dxil);
    let digest = blake3::hash(&buf);
    buf.extend_from_slice(digest.as_bytes());
    atomic_write(path, &buf);
}

fn atomic_write(path: &Path, bytes: &[u8]) {
    let pid = std::process::id();
    let tid = std::thread::current().id();
    let tmp = path.with_extension(format!("tmp.{pid}.{tid:?}"));
    if std::fs::write(&tmp, bytes).is_ok() {
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::rootsig;

    #[test]
    fn keep_pack_list_is_sorted_unique_and_matches_replace_dir() {
        assert_eq!(KEEP_PACK_OR_OWN.len(), 111);
        for w in KEEP_PACK_OR_OWN.windows(2) {
            assert!(w[0] < w[1], "KEEP_PACK_OR_OWN not strictly sorted at {:#018x} >= {:#018x}", w[0], w[1]);
        }
        assert!(keep_pack_or_own(0x002e_93a6_cc2a_a355));
        assert!(keep_pack_or_own(0xb1eb_5db3_61c1_0621));
        assert!(keep_pack_or_own(0xf22a_76fc_b967_ee59));
        assert!(keep_pack_or_own(0xf607_780a_a8e5_02d0));
        assert!(!keep_pack_or_own(0xbe6c_e5d8_49d5_1127));
        let replace_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        if let Ok(rd) = std::fs::read_dir(&replace_dir) {
            let mut on_disk: Vec<u64> = rd
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    if !name.ends_with(".hlsl") {
                        return None;
                    }
                    let hex = name.split('.').next()?;
                    u64::from_str_radix(hex, 16).ok()
                })
                .collect();
            on_disk.sort_unstable();
            on_disk.dedup();
            assert_eq!(KEEP_PACK_OR_OWN, on_disk.as_slice(), "KEEP_PACK_OR_OWN diverged from shaders/replace/*.hlsl");
        }
    }

    #[test]
    fn amd_native_translates_real_console_shaders_and_roundtrips_disk_cache() {
        let Some(raw_bin) = std::env::var_os("HURRICANE_TEST_RAW_SHADERS")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
        else {
            return;
        };

        // Configure AMD RDNA 2 Wave64 host settings identical to RX 6900 XT runtime init.
        configure_host(super::super::card::AMD, 0x73bf, true, true);

        let bytes = std::fs::read(&raw_bin).expect("read created-shaders.bin");
        let Some(mut rest) = bytes.strip_prefix(b"VICPSHD1") else {
            panic!("unexpected header in {}", raw_bin.display());
        };

        let tmp = std::env::temp_dir().join(format!("hurricane_amd_shaders_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let amd = AmdShaders::new(&tmp, true, false, true);

        let mut tested_ps = 0usize;
        let mut tested_cs = 0usize;
        let mut tested_vs = 0usize;
        let mut tested_ms = 0usize;
        let mut tested_quad = 0usize;
        let mut disk_samples: Vec<(u64, Stage, usize)> = Vec::new();

        while let Some((len_bytes, behind)) = rest.split_first_chunk::<4>() {
            let len = u32::from_le_bytes(*len_bytes) as usize;
            let Some((code, more)) = behind.split_at_checked(len) else { break };
            rest = more;
            let hash = created::hash(code);
            if keep_pack_or_own(hash) {
                continue;
            }
            let Ok(hw_stage) = emit::translation_stage(code) else { continue };
            let (stage_num, stage) = match hw_stage {
                HwStage::Ps if tested_ps < 6 => (1u8, Stage::Pixel),
                HwStage::Cs if tested_cs < 6 => (5u8, Stage::Compute),
                HwStage::Vs if tested_vs < 4 => (0u8, Stage::Vertex),
                HwStage::Ms if tested_ms < 4 => (7u8, Stage::Mesh),
                _ => continue,
            };

            // Before record_raw, lookup must return Deferred (never fall back to NVIDIA pack).
            assert!(matches!(amd.lookup(hash, stage), AmdLookup::Deferred));
            assert!(!amd.is_ready(hash, stage));

            amd.record_raw(stage_num, hash, code);
            assert!(amd.is_ready(hash, stage));

            let AmdLookup::Hit(prog) = amd.lookup(hash, stage) else {
                panic!("AMD translation failed for {stage:?} {hash:016x}");
            };
            assert!(prog.code.is_own(), "AMD-translated code must hash into Compiled cache key");
            assert!(prog.code.starts_with(b"DXBC"));

            // Root signature must build cleanly from the translated VSH5 bindings.
            let sig = rootsig::build(&[(stage, &prog.bindings)], false)
                .unwrap_or_else(|e| panic!("rootsig failed for {stage:?} {hash:016x}: {e}"));
            assert!(!sig.bytes.is_empty());

            // Verify GPU root signature creation and (when wave size matches host GPU) live PSO creation.
            if let Some(gpu) = crate::render::testgpu::Gpu::get() {
                let rs: windows::Win32::Graphics::Direct3D12::ID3D12RootSignature =
                    unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }
                        .unwrap_or_else(|e| panic!("D3D12 CreateRootSignature failed for {stage:?} {hash:016x}: {e}; debug={:?}", gpu.complaints()));
                if stage == Stage::Compute {
                    let mut opts1 = windows::Win32::Graphics::Direct3D12::D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
                    let host_wave64 = unsafe {
                        gpu.device.CheckFeatureSupport(
                            windows::Win32::Graphics::Direct3D12::D3D12_FEATURE_D3D12_OPTIONS1,
                            (&raw mut opts1).cast(),
                            size_of_val(&opts1) as u32,
                        )
                    }
                    .is_ok()
                        && opts1.WaveLaneCountMax >= 64;
                    let desc = windows::Win32::Graphics::Direct3D12::D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::ManuallyDrop::new(Some(rs.clone())),
                        CS: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_BYTECODE {
                            pShaderBytecode: prog.code.as_ptr().cast(),
                            BytecodeLength: prog.code.len(),
                        },
                        ..Default::default()
                    };
                    let pso: windows::core::Result<windows::Win32::Graphics::Direct3D12::ID3D12PipelineState> =
                        unsafe { gpu.device.CreateComputePipelineState(&desc) };
                    std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
                    if host_wave64 {
                        pso.unwrap_or_else(|e| panic!("D3D12 CreateComputePipelineState failed for cs {hash:016x}: {e}; debug={:?}", gpu.complaints()));
                    } else if let Err(e) = pso {
                        let complaints = gpu.complaints();
                        // On a Wave32-only GPU (NVIDIA), only WaveSize(64) mismatch is expected; any root-sig / DXIL validation error must fail!
                        let wave_mismatch = complaints
                            .iter()
                            .any(|c| c.contains("wave lane count of 64") || c.contains("WaveSize") || c.contains("WaveLaneCountMax"));
                        assert!(
                            wave_mismatch || complaints.is_empty(),
                            "unexpected D3D12 error for cs {hash:016x}: {e}; debug={complaints:?}"
                        );
                    }
                }
            }

            disk_samples.push((hash, stage, prog.code.len()));
            match stage {
                Stage::Pixel => {
                    tested_ps += 1;
                    if tested_quad < 2 {
                        let AmdLookup::Hit(qprog) = amd.lookup(hash, Stage::Quad) else {
                            panic!("AMD quad-masked translation failed for ps {hash:016x}");
                        };
                        assert!(qprog.code.starts_with(b"DXBC"));
                        rootsig::build(&[(Stage::Quad, &qprog.bindings)], false).expect("quad rootsig");
                        disk_samples.push((hash, Stage::Quad, qprog.code.len()));
                        tested_quad += 1;
                    }
                }
                Stage::Compute => tested_cs += 1,
                Stage::Vertex => tested_vs += 1,
                Stage::Mesh => tested_ms += 1,
                Stage::Quad => {}
            }
            if tested_ps >= 6 && tested_cs >= 6 && tested_vs >= 4 && tested_ms >= 4 && tested_quad >= 2 {
                break;
            }
        }

        assert!(tested_ps > 0 && tested_cs > 0, "expected real PS and CS shaders in created-shaders.bin");

        // Fresh AmdShaders instance with NO raw shaders loaded must hit AMDS1 disk cache directly.
        let amd2 = AmdShaders::new(&tmp, true, false, true);
        for &(hash, stage, expected_len) in &disk_samples {
            assert!(amd2.is_ready(hash, stage), "disk cache should make {stage:?} {hash:016x} ready");
            let AmdLookup::Hit(prog) = amd2.lookup(hash, stage) else {
                panic!("disk cache miss for {stage:?} {hash:016x}");
            };
            assert_eq!(prog.code.len(), expected_len);
        }
        assert_eq!(amd2.disk_hits.load(Relaxed) as usize, disk_samples.len());
        drop(amd);
        drop(amd2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn is_in_memory_and_single_flight_waiters_work_cleanly() {
        let tmp = std::env::temp_dir().join(format!("hurricane_amd_flight_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let amd = AmdShaders::new(&tmp, false, true, true);

        // Replacement hashes are always fast/in-memory; unknown hashes are not.
        assert!(amd.is_in_memory(0x002e_93a6_cc2a_a355, Stage::Compute));
        let test_hash = 0x1111_2222_3333_4444u64;
        assert!(!amd.is_in_memory(test_hash, Stage::Pixel));

        // Simulate an active in-flight leader; a concurrent lookup must wait until the leader finishes
        // and then observe the inserted translated cache entry without starting duplicate work.
        let key = (Stage::Pixel, test_hash);
        let flight: Flight = Arc::new((Mutex::new(false), Condvar::new()));
        amd.in_flight.lock().unwrap().insert(key, flight.clone());

        let amd_waiter = amd.clone();
        let waiter = std::thread::spawn(move || amd_waiter.lookup(test_hash, Stage::Pixel));

        // Give waiter a moment to park on the condvar, then publish a fallback result and release guard.
        std::thread::sleep(std::time::Duration::from_millis(20));
        amd.translated.write().unwrap().insert(key, None);
        {
            let _guard = FlightGuard { map: &amd.in_flight, key, flight };
        }

        assert!(matches!(waiter.join().unwrap(), AmdLookup::Fallback));
        assert!(amd.is_in_memory(test_hash, Stage::Pixel));
        drop(amd);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
