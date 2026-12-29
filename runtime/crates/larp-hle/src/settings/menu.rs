//! The settings menu over the game (Prototype A — Architectural Split-Pane):
//! toggled with F10, driven by mouse (hover, LMB/RMB, clickable preset pills,
//! toggle switches, clickable slider tracks, `< >` steppers, wheel, `[x]` close),
//! keyboard arrows / Enter / Escape / Tab, or gamepad. While it is open, the
//! title receives no pad, keyboard, or mouse input.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use larp_game::settings::{Page, Target, When};
use larp_gpu::overlay::{
    self, MenuControl, MenuHit, MenuInspector, MenuRow, MenuView, PresetPill, RowZone, StatusTone,
};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, HTCLIENT, IDC_ARROW, LoadCursorW, SetCursor, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_SETCURSOR,
};

use crate::modules::gameinput::mnk;
use crate::vehicle::AutoCenterMode;

use super::{Opt, Pick, QUEUED, State, parse, save, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// F7 switches the `first_person` option even when the menu is closed.
pub const FIRST_PERSON: u32 = 0x200;
/// Keep each host slot and the selected HID input distinct from Escape.
pub(crate) const PAD_BACK: u32 = 0x400;
pub(crate) const BACK_PADS: usize = 5;
pub(crate) const SCRIPT_BACK: u32 = PAD_BACK << BACK_PADS;
const BACK_SOURCES: u32 = BACK | SCRIPT_BACK | (((1 << BACK_PADS) - 1) * PAD_BACK);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BackPads {
    pub held: u32,
    pub ids: [u64; BACK_PADS],
}

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);

/// Rows shown simultaneously in the left scrollable list pane.
const VISIBLE: usize = 10;

const PAGES: [Page; 2] = [Page::Picture, Page::Untested];
const CONTROLS_PAGE: usize = 2;
const PAGE_COUNT: usize = 3;

const TAB_NAMES_RU: [&str; PAGE_COUNT] = ["Графика", "Дополнительно", "Управление"];
const TAB_NAMES_EN: [&str; PAGE_COUNT] = ["Graphics", "Advanced", "Controls"];

fn lang_is_english(env_val: Option<&str>, lang_id: u16) -> bool {
    match env_val.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("en") => true,
        Some(v) if v.eq_ignore_ascii_case("ru") => false,
        _ => (lang_id & 0x3ff) != 0x19,
    }
}

fn is_english() -> bool {
    static ENGLISH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENGLISH.get_or_init(|| {
        let env_val = std::env::var("LARP_LANG").ok();
        #[cfg(windows)]
        let lang_id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        #[cfg(not(windows))]
        let lang_id = 0x0409u16;
        lang_is_english(env_val.as_deref(), lang_id)
    })
}

fn tab_names(en: bool) -> [&'static str; PAGE_COUNT] {
    if en { TAB_NAMES_EN } else { TAB_NAMES_RU }
}

const AIM_SENS_STEPS: &[f32] = &[
    0.0004, 0.0006, 0.0008, 0.0010, 0.0012, 0.0015, 0.0018, 0.0022, 0.0026, 0.0030, 0.0040, 0.0050,
    0.0060,
];

const STICK_SENS_STEPS: &[f32] = &[0.045, 0.075, 0.100, 0.135, 0.175, 0.220, 0.280, 0.350];

// ---------------------------------------------------------------------------
// 9 Safe Graphics Presets — ONLY verified Page::Picture keys (ZERO untested RT/BVH!)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum GraphicsPreset {
    /// More aggressive than VeryLow (maximum FPS, shadows off, 5% draw, 2% crowd/traffic).
    UltraLow,
    VeryLow,
    Low,
    Medium,
    High,
    Ultra,
    /// VeryLow CPU/draw-call footprint with crisp textures, GI/soft shadows & SSR water.
    PrettyLow,
    /// Balanced signature profile tuned specifically for Xeon E5-2689 + GTX 1070 Ti 8GB.
    SandyPascalPc,
    /// Hybrid 37 high-FPS profile tuned for GTX 1060/1070/1070 Ti (15% draw, close shadows, crisp -1 textures).
    SandyPascalBoost,
    /// User's custom profile, always persisted independently in settings-custom.ini.
    #[default]
    Custom,
}

impl GraphicsPreset {
    pub(super) const ALL: [Self; 10] = [
        Self::UltraLow,
        Self::VeryLow,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Ultra,
        Self::PrettyLow,
        Self::SandyPascalPc,
        Self::SandyPascalBoost,
        Self::Custom,
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::UltraLow => "ultra_low",
            Self::VeryLow => "very_low",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Ultra => "ultra",
            Self::PrettyLow => "pretty_low",
            Self::SandyPascalPc => "sandypascal_pc",
            Self::SandyPascalBoost => "sandypascal_boost",
            Self::Custom => "custom",
        }
    }

    pub(super) fn from_id(s: &str) -> Option<Self> {
        match s.trim() {
            "ultra_low" => Some(Self::UltraLow),
            "very_low" => Some(Self::VeryLow),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "ultra" => Some(Self::Ultra),
            "pretty_low" => Some(Self::PrettyLow),
            "sandypascal_pc" => Some(Self::SandyPascalPc),
            "sandypascal_boost" => Some(Self::SandyPascalBoost),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub(super) fn pill_label(self, en: bool) -> &'static str {
        if en {
            match self {
                Self::UltraLow => "Max FPS",
                Self::VeryLow => "Very Low",
                Self::Low => "Low",
                Self::Medium => "Medium",
                Self::High => "High",
                Self::Ultra => "Ultra",
                Self::PrettyLow => "Pretty Low",
                Self::SandyPascalPc => "Xeon + 1070 Ti",
                Self::SandyPascalBoost => "Boost FPS",
                Self::Custom => "Custom",
            }
        } else {
            match self {
                Self::UltraLow => "Макс. FPS",
                Self::VeryLow => "Оч. низкий",
                Self::Low => "Низкий",
                Self::Medium => "Средний",
                Self::High => "Высокий",
                Self::Ultra => "Ультра",
                Self::PrettyLow => "Красивый Low",
                Self::SandyPascalPc => "Xeon + 1070 Ti",
                Self::SandyPascalBoost => "Буст FPS",
                Self::Custom => "Свои настройки",
            }
        }
    }

    fn is_special(self) -> bool {
        matches!(self, Self::PrettyLow | Self::SandyPascalPc | Self::SandyPascalBoost | Self::Custom)
    }

    fn title_text(self, en: bool) -> &'static str {
        if en {
            match self {
                Self::UltraLow => "Preset: Max FPS (Ultra-Low)",
                Self::VeryLow => "Preset: Very Low",
                Self::Low => "Preset: Low",
                Self::Medium => "Preset: Medium",
                Self::High => "Preset: High",
                Self::Ultra => "Preset: Ultra (Safe 8 GB)",
                Self::PrettyLow => "Preset: Pretty Low",
                Self::SandyPascalPc => "Preset: Xeon + GTX 1070 Ti",
                Self::SandyPascalBoost => "Preset: SandyPascal Boost (22-25+ FPS)",
                Self::Custom => "Preset: Custom",
            }
        } else {
            match self {
                Self::UltraLow => "Пресет: Макс. FPS (Ультра-низкий)",
                Self::VeryLow => "Пресет: Очень низкий",
                Self::Low => "Пресет: Низкий",
                Self::Medium => "Пресет: Средний",
                Self::High => "Пресет: Высокий",
                Self::Ultra => "Пресет: Ультра (безопасный 8 ГБ)",
                Self::PrettyLow => "Пресет: Красивый Low",
                Self::SandyPascalPc => "Пресет: Для Xeon + GTX 1070 Ti",
                Self::SandyPascalBoost => "Пресет: Буст FPS (22-25+ FPS)",
                Self::Custom => "Пресет: Свои настройки",
            }
        }
    }

    fn about_text(self, en: bool) -> &'static str {
        if en {
            match self {
                Self::UltraLow => "More aggressive than Very Low: shadows off, 5% draw distance, 2% crowd/traffic, textures -3, minimal LOD. Maximum FPS in dense city areas.",
                Self::VeryLow => "Minimal CPU load: 1 near shadow cascade, 10% draw distance, 10% crowd/traffic, textures -2, 256x128 water without SSR.",
                Self::Low => "High FPS with clean near shadows (2 cascades), 30% draw distance, 25% crowd/traffic, textures -1, and SSR water reflections.",
                Self::Medium => "Balanced preset: full textures, 2 shadow cascades, medium GI & soft shadows, 60% draw distance, 65% crowd & traffic.",
                Self::High => "High quality verified settings: all shadow cascades, 80% draw, 85% crowd/traffic, high GI & shadows, 4 SSRO samples, tree tessellation, and 512x256 SSR water.",
                Self::Ultra => "Maximum OOM-safe settings for 8 GB+ VRAM: full textures, all shadows, 100% draw/crowd/traffic, high volumetrics, 8 SSRO samples, and 1024x512 water (no unsafe RT fields).",
                Self::PrettyLow => "Very Low CPU/draw-call footprint (10% draw distance) with crisp visuals: full sharp textures (mip -1), medium GI, soft shadows, 2 cascades, and SSR water.",
                Self::SandyPascalPc => "Balanced signature profile for Xeon E5-2689 + GTX 1070 Ti: trims CPU-heavy distant shadows (30% draw, 2 cascades, 25% traffic) while keeping sharp textures (-1, mip -1), medium GI, and SSR water within 8 GB VRAM.",
                Self::SandyPascalBoost => "Hybrid 37 performance profile for GTX 1060/1070/1070 Ti: 20% draw distance, 1 close shadow cascade, 10% crowd/traffic, low GI/volumetrics, sharp -1 textures (mip -0.5). Pair with FSR Performance for 22-25+ real FPS (66-75+ MVFG 3x).",
                Self::Custom => "Your personal profile stored in settings-custom.ini. Always saved separately and never overwritten by built-in presets.",
            }
        } else {
            match self {
                Self::UltraLow => "Агрессивнее «Очень низкого»: тени отключены, дальность 5%, толпа/трафик 2%, текстуры -3, минимальный LOD. Максимум FPS в тяжёлом городе.",
                Self::VeryLow => "Минимальная нагрузка на CPU: 1 ближний каскад теней, дальность 10%, толпа и трафик 10%, текстуры -2, вода 256×128 без SSR.",
                Self::Low => "Высокий FPS с нормальными ближними тенями (2 каскада), дальностью 30%, толпой/трафиком 25%, текстурами -1 и отражениями воды SSR.",
                Self::Medium => "Сбалансированный пресет: полные текстуры, 2 каскада теней, среднее GI и мягкие тени, дальность 60%, толпа и трафик 65%.",
                Self::High => "Высокое качество проверенных настроек: все каскады теней, дальность 80%, толпа/трафик 85%, высокое GI/тени, 4 сэмпла SSRO, тесселяция деревьев и вода 512×256 SSR.",
                Self::Ultra => "Максимум OOM-безопасных настроек для 8+ ГБ VRAM: полные текстуры, все тени, дальность/толпа/трафик 100%, высокий туман, 8 сэмплов SSRO и вода 1024×512 (без опасных RT-полей).",
                Self::PrettyLow => "Нагрузка CPU как на «Очень низком» (дальность 10%, минимум draw calls), но красивая картинка: полные чёткие текстуры (mip -1), среднее GI, мягкие тени, 2 каскада и SSR воды.",
                Self::SandyPascalPc => "Добротный пресет под Xeon E5-2689 + GTX 1070 Ti: режет CPU-тяжёлые дальние тени и лишние draw calls (дальность 30%, 2 каскада, трафик 25%), но держит чёткие текстуры (-1, mip -1), среднее GI, мягкие тени и SSR воды в рамках 8 ГБ VRAM.",
                Self::SandyPascalBoost => "Гибрид 37 профиль под 22-25+ реальных FPS на GTX 1060/1070/1070 Ti: дальность 20%, 1 ближний каскад теней, толпа/трафик 10%, низкий GI/туман, но чёткие текстуры (-1, mip -0.5). В паре с FSR Производительность даёт 66-75+ FPS с MVFG 3x.",
                Self::Custom => "Твой личный профиль из settings-custom.ini. Всегда сохраняется отдельно и никогда не перезаписывается другими пресетами.",
            }
        }
    }

    fn from_index(i: usize) -> Self {
        Self::ALL[i % Self::ALL.len()]
    }
}

/// Safe live graphics & texture streaming keys managed by presets.
/// Covers BOTH `Page::Picture` and verified safe quality/streaming keys (shadows,
/// lighting, reflections, water, volumetrics, foliage, ped/vehicle/weapon texture
/// caps, and texture streaming speed `max_tex_upgrades_per_frame`) so switching
/// presets visibly updates the real renderer and eliminates slow texture loading.
/// Deliberately EXCLUDES all dangerous RT/BVH/async/transfer/VRS/MSAA fields so
/// switching presets live NEVER triggers engine crashes or alias-pool OOM on Pascal.
const PRESET_KEYS: &[&str] = &[
    // Core verified picture & CPU draw-call controls
    "texture_detail",
    "draw_scale",
    "crowd_density",
    "traffic_density",
    "motion_blur",
    "shadow_rendering",
    "global_illumination_quality",
    "grass_lod",
    "lod_scale",
    "small_cull_threshold",
    "shadow_soft_shadows",
    "ssro_sample_count",
    "water_reflection_res_x",
    "water_reflection_res_y",
    "water_reflection_ssr",
    "manual_mip_bias",
    // Texture streaming speed & per-category texture quality caps
    "max_tex_upgrades_per_frame",
    "texture_streaming_quality",
    "tex_lod_scale_global",
    "tex_lod_scale_lod",
    "tex_lod_scale_slod1",
    "tex_lod_scale_slod2",
    "tex_lod_scale_slod3",
    "tex_lod_scale_slod4",
    "ped_max_texture_quality",
    "ped_prop_max_texture_quality",
    "vehicle_max_texture_quality",
    "weapon_max_texture_quality",
    // Real rendering quality levels (shadows, lighting, effects, world).
    // Excludes heavy AliasPool-recreating keys (mirror_quality, volumetrics_lighting_quality,
    // water_lighting_quality, water_simulation_quality, deepsurface_quality) so preset
    // switching never triggers 6s AliasPool stalls + 10s WDDM VRAM paging hitches.
    "directional_shadow_quality",
    "local_shadow_quality",
    "lighting_quality",
    "particle_quality",
    "volumetrics_quality",
    "water_quality",
    "water_surface_wave_sim_quality",
    "water_tessellation_quality",
    "directional_screen_space_shadow_quality",
    "world_height_shadow_quality",
    "tree_quality",
    "decal_quality",
    "imposter_quality",
    "pom_quality",
    "subsurface_scatter_quality",
    "alpha_transmission",
    "timecycle_quality",
    "shadow_alpha_shadow_quality",
    "shadow_grass_shadows",
    "shadow_long_shadows",
    "shadow_particle_shadows",
];

fn is_preset_key(key: &str) -> bool {
    PRESET_KEYS.contains(&key)
}

fn preset_value(preset: GraphicsPreset, key: &str) -> &'static str {
    use GraphicsPreset::*;
    match key {
        "texture_detail" => match preset {
            UltraLow => "3 levels down",
            VeryLow => "2 levels down",
            Low | PrettyLow | SandyPascalPc | SandyPascalBoost => "1 level down",
            Medium | High | Ultra => "full",
            Custom => "default",
        },
        "draw_scale" => match preset {
            UltraLow => "5%",
            VeryLow | PrettyLow => "10%",
            SandyPascalBoost => "20%",
            Low | SandyPascalPc => "30%",
            Medium => "60%",
            High => "80%",
            Ultra => "100%",
            Custom => "default",
        },
        "crowd_density" => match preset {
            UltraLow => "2%",
            VeryLow | PrettyLow | SandyPascalBoost => "10%",
            Low | SandyPascalPc => "25%",
            Medium => "65%",
            High => "85%",
            Ultra => "100%",
            Custom => "default",
        },
        "traffic_density" => match preset {
            UltraLow => "2%",
            VeryLow | PrettyLow | SandyPascalBoost => "10%",
            Low | SandyPascalPc => "25%",
            Medium => "65%",
            High => "85%",
            Ultra => "100%",
            Custom => "default",
        },
        "motion_blur" => "off",
        "shadow_rendering" => match preset {
            UltraLow => "off",
            VeryLow | SandyPascalBoost => "close",
            PrettyLow | Low | SandyPascalPc | Medium => "near",
            High | Ultra => "all",
            Custom => "default",
        },
        "global_illumination_quality"
        | "shadow_soft_shadows"
        | "volumetrics_quality"
        | "volumetrics_lighting_quality" => match preset {
            UltraLow | VeryLow | Low | SandyPascalBoost => "low",
            PrettyLow | SandyPascalPc | Medium => "medium",
            High | Ultra => "high",
            Custom => "default",
        },
        "directional_shadow_quality"
        | "local_shadow_quality"
        | "lighting_quality"
        | "particle_quality"
        | "water_quality"
        | "water_lighting_quality"
        | "water_simulation_quality"
        | "water_surface_wave_sim_quality"
        | "water_tessellation_quality"
        | "tessellation"
        | "tree_quality"
        | "decal_quality"
        | "imposter_quality"
        | "pom_quality"
        | "subsurface_scatter_quality"
        | "deepsurface_quality"
        | "alpha_transmission"
        | "timecycle_quality" => match preset {
            UltraLow | VeryLow | Low | SandyPascalBoost => "low",
            PrettyLow | SandyPascalPc | Medium => "medium",
            High => "high",
            Ultra => "ultra",
            Custom => "default",
        },
        "mirror_quality" => match preset {
            UltraLow | VeryLow | Low | SandyPascalPc | SandyPascalBoost => "low",
            PrettyLow | Medium => "medium",
            High => "high",
            Ultra => "ultra",
            Custom => "default",
        },
        "shadow_alpha_shadow_quality" | "shadow_grass_shadows" => match preset {
            UltraLow | VeryLow | Low | PrettyLow | SandyPascalPc | SandyPascalBoost => "low",
            Medium => "medium",
            High => "high",
            Ultra => "ultra",
            Custom => "default",
        },
        "shadow_long_shadows" | "shadow_particle_shadows" => match preset {
            High | Ultra => "on",
            _ => "off",
        },
        "directional_screen_space_shadow_quality" | "world_height_shadow_quality" => match preset {
            UltraLow | VeryLow | Low | SandyPascalBoost => "0",
            PrettyLow | SandyPascalPc | Medium => "1",
            High => "2",
            Ultra => "3",
            Custom => "default",
        },
        "max_tex_upgrades_per_frame" => match preset {
            UltraLow | VeryLow | Low | SandyPascalBoost => "10",
            PrettyLow | SandyPascalPc | Medium | High | Ultra => "20",
            Custom => "default",
        },
        "texture_streaming_quality" => match preset {
            UltraLow | VeryLow => "low",
            Low | PrettyLow | SandyPascalPc | SandyPascalBoost | Medium => "medium",
            High | Ultra => "high",
            Custom => "default",
        },
        "tex_lod_scale_global" => match preset {
            UltraLow => "0.25",
            VeryLow => "0.5",
            Low | SandyPascalBoost => "0.75",
            PrettyLow | SandyPascalPc | Medium | High | Ultra => "1",
            Custom => "default",
        },
        "tex_lod_scale_lod" => match preset {
            UltraLow => "0.5",
            VeryLow | Low | SandyPascalBoost => "1",
            _ => "default",
        },
        "tex_lod_scale_slod1" => match preset {
            UltraLow => "1",
            VeryLow | Low | SandyPascalBoost => "2",
            _ => "default",
        },
        "tex_lod_scale_slod2" => match preset {
            UltraLow => "2",
            VeryLow | Low | SandyPascalBoost => "4",
            _ => "default",
        },
        "tex_lod_scale_slod3" => match preset {
            UltraLow => "4",
            VeryLow | Low | SandyPascalBoost => "8",
            _ => "default",
        },
        "tex_lod_scale_slod4" => match preset {
            UltraLow => "8",
            VeryLow | Low | SandyPascalBoost => "16",
            _ => "default",
        },
        "ped_max_texture_quality"
        | "ped_prop_max_texture_quality"
        | "vehicle_max_texture_quality"
        | "weapon_max_texture_quality" => match preset {
            UltraLow | VeryLow => "low",
            Low | SandyPascalBoost => "medium",
            PrettyLow | SandyPascalPc | Medium => "high",
            High | Ultra => "ultra",
            Custom => "default",
        },
        "grass_lod" => match preset {
            UltraLow | VeryLow | PrettyLow | SandyPascalBoost => "0.125",
            Low | SandyPascalPc => "0.25",
            Medium => "0.5",
            High => "0.75",
            Ultra => "1",
            Custom => "default",
        },
        "lod_scale" => match preset {
            // Keep >= 0.25 (RAGE's safe floor) so tree trunks & close sub-meshes never vanish.
            UltraLow | VeryLow | PrettyLow | SandyPascalBoost | Low => "0.25",
            SandyPascalPc | Medium => "0.5",
            High => "0.75",
            Ultra => "1",
            Custom => "default",
        },
        "small_cull_threshold" => match preset {
            // Keep <= 4 (RAGE's safe ceiling); higher values cull tree trunk bases and cause floating canopies.
            UltraLow | VeryLow | PrettyLow | SandyPascalBoost => "4",
            Low | SandyPascalPc => "2",
            Medium => "1",
            High | Ultra => "0.5",
            Custom => "default",
        },
        "ssro_sample_count" => match preset {
            UltraLow | VeryLow | Low | SandyPascalBoost => "1",
            PrettyLow | SandyPascalPc | Medium => "2",
            High => "4",
            Ultra => "8",
            Custom => "default",
        },
        "water_reflection_res_x" => match preset {
            UltraLow => "64",
            VeryLow | SandyPascalBoost => "256",
            PrettyLow | Low | SandyPascalPc | Medium | High => "512",
            Ultra => "1024",
            Custom => "default",
        },
        "water_reflection_res_y" => match preset {
            UltraLow => "32",
            VeryLow | SandyPascalBoost => "128",
            PrettyLow | Low | SandyPascalPc | Medium | High => "256",
            Ultra => "512",
            Custom => "default",
        },
        "water_reflection_ssr" => match preset {
            UltraLow | VeryLow | SandyPascalBoost => "off",
            _ => "on",
        },
        "manual_mip_bias" => match preset {
            UltraLow => "0.5",
            VeryLow | Low => "0",
            Medium | SandyPascalBoost => "-0.5",
            PrettyLow | SandyPascalPc | High | Ultra => "-1",
            Custom => "default",
        },
        _ => "default",
    }
}

/// Saves all preset-managed keys from `opts` to `settings-custom.ini` so the
/// user's custom settings are always preserved independently of active presets.
pub(super) fn save_custom_snapshot(path: &Path, opts: &[Opt]) -> std::io::Result<()> {
    let mut out = String::from(
        "; SandyPascal: сохранённый профиль «Свои настройки».\n\
         ; Не перезаписывается при переключении на встроенные пресеты.\n",
    );
    for opt in opts {
        if !is_preset_key(opt.def.key) {
            continue;
        }
        let val = opt.wanted.map_or("default", |i| opt.def.choices[i].text);
        out.push_str(&format!("{} = {}\n", opt.def.key, val));
    }
    let tmp = path.with_extension("ini.new");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, path)
}

fn load_custom_snapshot(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with([';', '#', '[']) {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    map
}

pub(super) fn preset_matches_opts(preset: GraphicsPreset, opts: &[Opt]) -> bool {
    if preset == GraphicsPreset::Custom {
        return true;
    }
    for opt in opts {
        if !is_preset_key(opt.def.key) || opt.env.is_some() {
            continue;
        }
        let expected = parse(opt.def, preset_value(preset, opt.def.key));
        if expected != Some(opt.wanted) {
            return false;
        }
    }
    true
}

fn save_active_preset(path: &Path, preset: GraphicsPreset) {
    let _ = std::fs::write(path, preset.id());
}

fn has_preset_bar(s: &State) -> bool {
    s.opts.iter().any(|o| is_preset_key(o.def.key))
}

fn page_opts(s: &State, page: usize) -> Vec<usize> {
    (0..s.opts.len())
        .filter(|&i| s.opts[i].def.page == PAGES[page] && !s.opts[i].def.at_launch() && !s.opts[i].def.ini_only())
        .collect()
}

fn apply_preset(s: &mut State, target: GraphicsPreset) {
    if s.preset == GraphicsPreset::Custom && !s.preset_modified && target != GraphicsPreset::Custom {
        let _ = save_custom_snapshot(&s.custom_path, &s.opts);
    }

    let custom_map = if target == GraphicsPreset::Custom {
        if !s.custom_path.exists() {
            let _ = save_custom_snapshot(&s.custom_path, &s.opts);
        }
        Some(load_custom_snapshot(&s.custom_path))
    } else {
        None
    };

    let mut changed_count = 0usize;
    for (index, opt) in s.opts.iter_mut().enumerate() {
        if !is_preset_key(opt.def.key) || opt.env.is_some() {
            continue;
        }
        let raw_val = match &custom_map {
            Some(map) => match map.get(opt.def.key) {
                Some(v) => v.as_str(),
                None => continue,
            },
            None => preset_value(target, opt.def.key),
        };
        let Some(to) = parse(opt.def, raw_val) else {
            continue;
        };
        if opt.wanted == to {
            continue;
        }
        opt.wanted = to;
        let text = to.map_or("default", |i| opt.def.choices[i].text);
        s.file.set(opt.def.key, text, opt.def.page);
        if !matches!(opt.when(s.live), When::Start(_)) {
            stage(&mut s.menu, index);
        }
        changed_count += 1;
    }

    s.preset = target;
    s.preset_modified = false;
    save_active_preset(&s.preset_path, target);
    let saved = save(&s.path, &s.file.text());
    println!(
        "settings       menu: preset -> {} ({changed_count} keys updated; {})",
        target.id(),
        if saved.is_ok() { "saved" } else { "save failed" }
    );
    let en = is_english();
    s.menu.note = Some(match (target, saved) {
        (GraphicsPreset::Custom, Ok(())) => {
            if en {
                "Custom preset will apply on F10 close.".to_owned()
            } else {
                "«Свои настройки» применятся при закрытии F10.".to_owned()
            }
        }
        (_, Ok(())) => {
            if en {
                format!("Preset '{}' will apply on F10 close.", target.pill_label(true))
            } else {
                format!("Пресет «{}» применится при закрытии F10.", target.pill_label(false))
            }
        }
        (_, Err(e)) => {
            if en {
                format!("Failed to save settings.ini ({e}).")
            } else {
                format!("Ошибка сохранения settings.ini ({e}).")
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Russian localization helpers (settings.ini keys/values stay English!)
// ---------------------------------------------------------------------------

fn label_text(key: &str, fallback: &'static str, en: bool) -> &'static str {
    if en {
        return match key {
            "lighting_preset" => "Lighting Preset (Day/Night)",
            _ => fallback,
        };
    }
    label_ru(key, fallback)
}

fn about_opt_text(key: &str, fallback: &'static str, en: bool) -> &'static str {
    if en {
        return match key {
            "lighting_preset" => "Live Pascal lighting balance (applies in 1 frame): 'Day / Indoor' lifts dark interiors, 'Night / Contrast' deepens night shadows and tames reflection glare.",
            "reflection_quality" => "Reflection quality (requires restart to prevent blocky buffers on GTX 10).",
            _ => fallback,
        };
    }
    about_ru(key, fallback)
}

fn value_en(text: &str) -> String {
    match text {
        "default" => "Default".to_owned(),
        "day / indoor" => "Day / Indoor".to_owned(),
        "night / contrast" => "Night / Contrast".to_owned(),
        "off" => "Off".to_owned(),
        "on" => "On".to_owned(),
        "low" => "Low".to_owned(),
        "medium" => "Medium".to_owned(),
        "high" => "High".to_owned(),
        "ultra" => "Ultra".to_owned(),
        "all" => "All".to_owned(),
        "near" => "Near (2)".to_owned(),
        "close" => "1 Cascade".to_owned(),
        "full" => "Full".to_owned(),
        "1 level down" => "-1 Level".to_owned(),
        "2 levels down" => "-2 Levels".to_owned(),
        "3 levels down" => "-3 Levels".to_owned(),
        "borderless" => "Borderless".to_owned(),
        "windowed" => "Windowed".to_owned(),
        "native" => "Native".to_owned(),
        "ultra quality" => "Ultra Quality".to_owned(),
        "quality" => "Quality".to_owned(),
        "balanced" => "Balanced".to_owned(),
        "performance" => "Performance".to_owned(),
        "ultra performance" => "Ultra Perf.".to_owned(),
        "fsr" => "FSR".to_owned(),
        "dlss" => "DLSS".to_owned(),
        "xess" => "XeSS".to_owned(),
        "mvfg" => "MVFG".to_owned(),
        "Game Default (TAAU)" => "Game Default (TAAU)".to_owned(),
        "stock" => "Default".to_owned(),
        "title" => "Game".to_owned(),
        "auto (1.5s)" => "Auto (1.5s)".to_owned(),
        _ => {
            if let Some(inner) = text.strip_prefix("default (").and_then(|s| s.strip_suffix(')')) {
                let inner_en = match inner {
                    "on" => "On",
                    "off" => "Off",
                    "all" => "All",
                    "full" => "Full",
                    "borderless" => "Borderless",
                    "launcher" => "Launcher",
                    "performance" => "Perf.",
                    "DLSS where the card has it, else FSR" => "DLSS/FSR",
                    other => other,
                };
                format!("Auto ({inner_en})")
            } else if let Some(inner) = text.strip_prefix("title (").and_then(|s| s.strip_suffix(')')) {
                format!("Game ({})", value_en(inner))
            } else {
                text.to_owned()
            }
        }
    }
}

fn value_text(text: &str, en: bool) -> String {
    if en { value_en(text) } else { value_ru(text) }
}

fn label_ru(key: &str, fallback: &'static str) -> &'static str {
    match key {
        "display_mode" => "Режим окна",
        "hdr" => "HDR10",
        "frame_rate" => "Лимит FPS",
        "upscaler" => "Апскейлер",
        "upscaler_mode" => "Режим апскейлера",
        "upscaler_sharpening" => "Резкость апскейлера",
        "upscaler_sharpener" => "Фильтр резкости DLSS",
        "ray_reconstruction" => "Реконструкция лучей (RR)",
        "frame_generation" => "Генерация кадров",
        "frame_generator" => "Генератор кадров",
        "reflex" => "NVIDIA Reflex",
        "texture_detail" => "Детализация текстур",
        "depth_of_field" => "Глубина резкости (DoF)",
        "first_person" => "Вид от 1-го лица (F7)",
        "vignette" => "Виньетка",
        "aim_vignette" => "Виньетка прицела/скорости",
        "dark_edges" => "Затемнение краёв экрана",
        "heat_haze" => "Марево от жары",
        "draw_scale" => "Дальность прорисовки",
        "crowd_density" => "Плотность толпы",
        "traffic_density" => "Плотность трафика",
        "scaling_mode" => "Масштаб рендера игры",
        "taa" => "Сглаживание (TAA)",
        "motion_blur" => "Размытие в движении",
        "motion_blur_limit" => "Лимит размытия",
        "motion_blur_scale" => "Сила размытия",
        "gamma" => "Гамма",
        "sync_interval" => "Интервал VSync",
        "shadow_rendering" => "Отрисовка теней",
        "dead_rt_skip" => "Пропуск мёртвых RT-пасов (без DXR)",
        "sun_shadow_tile_cap" => "Тайл теней солнца",
        "mirror_render_scale_cap" => "Лимит зеркал",
        "rain_fix" => "Фикс дождя (F10)",
        "global_illumination_quality" => "Глобальное освещение (GI)",
        "grass_lod" => "Дальность травы",
        "lod_scale" => "Дальность объектов (LOD)",
        "small_cull_threshold" => "Отсечение мелких объектов",
        "shadow_soft_shadows" => "Мягкие тени",
        "ssro_sample_count" => "Сэмплы отражений (SSRO)",
        "tree_tessellation_enabled" => "Тесселяция деревьев",
        "water_reflection_res_x" => "Отражения воды (ширина)",
        "water_reflection_res_y" => "Отражения воды (высота)",
        "water_reflection_ssr" => "Отражения воды (SSR)",
        "manual_mip_bias" => "Смещение чёткости текстур",
        "desired_fps" => "Целевой FPS (внутр.)",
        "directional_shadow_quality" => "Качество теней солнца",
        "graphics_quality_preset" => "Пресет движка (внутр.)",
        "lighting_quality" => "Качество освещения",
        "local_shadow_quality" => "Тени локальных источников",
        "mirror_quality" => "Качество зеркал",
        "particle_quality" => "Качество частиц",
        "reflection_quality" => "Качество отражений",
        "subsurface_scatter_quality" => "Подповерхностное рассеивание",
        "tessellation" => "Тесселяция",
        "texture_quality" => "Качество текстур",
        "volumetrics_quality" => "Объёмные эффекты (туман)",
        "water_quality" => "Качество воды",
        "async_compute_enabled" => "Асинхронные вычисления",
        "alpha_transmission" => "Свет сквозь листву и ткань",
        "bvh_quality" => "Качество структур RT (BVH)",
        "damage_models_enabled" => "Модели повреждений",
        "decal_quality" => "Качество декалей",
        "decoration_resolution_shift" => "Сдвиг текстур декора",
        "deepsurface_quality" => "Деформация снега и песка",
        "directional_screen_space_shadow_quality" => "Экранные тени солнца",
        "fur_display_quality" => "Качество меха",
        "hair_gpu_memory_budget" => "Бюджет VRAM для волос",
        "hair_simulation_quality" => "Симуляция волос",
        "tex_lod_scale_global" => "Дистанция текстур (все)",
        "tex_lod_scale_mat_high" => "Дистанция текстур (выс.)",
        "lighting_preset" => "Режим освещения (День/Ночь)",
        "tex_lod_scale_mat_med" => "Дистанция текстур (сред.)",
        "tex_lod_scale_mat_low" => "Дистанция текстур (низ.)",
        "tex_lod_scale_buildings" => "Дистанция текстур (здания)",
        "tex_lod_scale_objects" => "Дистанция текстур (объекты)",
        "tex_lod_scale_hd" => "Дистанция текстур (HD)",
        "tex_lod_scale_orphan_hd" => "Дистанция текстур (отд. HD)",
        "tex_lod_scale_lod" => "Дистанция текстур (дальние)",
        "tex_lod_scale_slod1" => "Дистанция текстур (SLOD 1)",
        "tex_lod_scale_slod2" => "Дистанция текстур (SLOD 2)",
        "tex_lod_scale_slod3" => "Дистанция текстур (SLOD 3)",
        "tex_lod_scale_slod4" => "Дистанция текстур (SLOD 4)",
        "max_tex_upgrades_per_frame" => "Апгрейдов текстур за кадр",
        "texture_streaming_quality" => "Стриминг текстур",
        "lens_flares_screen_res_div_exponent" => "Масштаб бликов линз",
        "ped_max_texture_quality" => "Лимит текстур NPC",
        "ped_prop_max_texture_quality" => "Лимит текстур одежды NPC",
        "pom_quality" => "Качество параллакса (POM)",
        "rt_directional_shadows" => "RT-тени солнца",
        "rt_local_shadows" => "RT-тени локального света",
        "rt_lod_light_shadows" => "RT-тени дальних огней",
        "rt_dynamic_shadows" => "RT-тени подвижных объектов",
        "shadow_alpha_shadow_quality" => "Тени прозрачных поверхн.",
        "shadow_alpha_tinted_shadows" => "Цветные тени прозрачных",
        "shadow_grass_shadows" => "Тени от травы",
        "shadow_long_shadows" => "Длинные тени",
        "shadow_particle_shadows" => "Тени частиц",
        "sharpen_intensity" => "Резкость (доп.)",
        "transfer_queues_enabled" => "Очереди передачи (Transfer)",
        "tree_quality" => "Качество деревьев",
        "imposter_quality" => "Качество импостеров",
        "vehicle_lod_bias" => "Смещение LOD транспорта",
        "vehicle_max_texture_quality" => "Лимит текстур транспорта",
        "vehicle_hd_count" => "Кол-во HD-автомобилей",
        "volumetrics_lighting_quality" => "Освещение объёмного тумана",
        "volumetrics_raymarch_resolution_unclamped" => "Полное разр. тумана",
        "water_lighting_quality" => "Освещение воды",
        "water_simulation_quality" => "Симуляция воды",
        "water_surface_wave_sim_quality" => "Симуляция волн воды",
        "water_tessellation_quality" => "Тесселяция воды",
        "weapon_max_texture_quality" => "Лимит текстур оружия",
        "world_height_shadow_quality" => "Тени карты высот",
        "map_msaa" => "Сглаживание карты (MSAA)",
        "vrs_enabled" => "VRS (переменный шейдинг)",
        "timecycle_quality" => "Качество циклов времени",
        _ => fallback,
    }
}

fn about_ru(key: &str, fallback: &'static str) -> &'static str {
    match key {
        "display_mode" => "Без рамки (Direct Flip, мгновенный Alt+Tab) или обычное окно. Alt+Enter переключает прямо в игре.",
        "hdr" => "Вывод HDR10 (BT.2020 PQ). Требует включённый HDR в Windows; иначе автоматически работает SDR.",
        "frame_rate" => "Целевой лимит кадров в секунду и шаг игрового таймера.",
        "upscaler" => "Масштабирование картинки: AMD FSR, NVIDIA DLSS, Intel XeSS или встроенный TAAU игры.",
        "upscaler_mode" => "Определяет баланс между чёткостью изображения и частотой кадров при масштабировании.",
        "upscaler_sharpening" => "Сила пост-резкости после апскейлинга (от выкл до 1.0).",
        "upscaler_sharpener" => "Фильтр резкости для DLSS: AMD RCAS или AMD CAS.",
        "ray_reconstruction" => "Шумоподавление лучей через DLSS Ray Reconstruction (требует nvngx_dlssd.dll).",
        "frame_generation" => "Генерация промежуточных кадров: 2x, 3x или 4x (для FSR — 2x, для MVFG — до 4x).",
        "frame_generator" => "Движок генерации кадров: MVFG (до 4x на GTX/RTX), FSR (2x), DLSS или XeSS.",
        "reflex" => "Режим низкой задержки NVIDIA Reflex. На видеокартах Pascal обычно стабильнее держать выключенным.",
        "texture_detail" => "Снижает детализацию потоковых текстур для экономии VRAM (см. панель F9).",
        "depth_of_field" => "Экспериментально. Выкл: убирает размытие глубины резкости.",
        "first_person" => "Переключает вид от первого лица пешком и в транспорте (также клавиша F7).",
        "vignette" => "Экспериментально. Выкл: убирает затемнение углов экрана.",
        "aim_vignette" => "Экспериментально. Выкл: убирает тёмную виньетку при прицеливании и высокой скорости.",
        "dark_edges" => "Экспериментально. Выкл: убирает градиентное затемнение краёв экрана.",
        "heat_haze" => "Экспериментально. Выкл: убирает искажение воздуха от жары.",
        "draw_scale" => "Общий масштаб дальности объектов и травы. Снижение заметно уменьшает draw calls CPU.",
        "crowd_density" => "Плотность пешеходов в городе (0–150%). Снижение разгружает CPU и AI.",
        "traffic_density" => "Плотность машин на дорогах и парковках (0–150%). Снижение разгружает CPU.",
        "scaling_mode" => "Внутренний масштаб рендера игры (используется, когда апскейлер отключён).",
        "taa" => "Временное сглаживание игры: 0 — выкл, 1 — стандарт, 2 — усиленное.",
        "motion_blur" => "Размытие в движении при повороте камеры и езде.",
        "motion_blur_limit" => "Максимальная длина шлейфа размытия (по умолчанию 16).",
        "motion_blur_scale" => "Сила размытия в движении (множитель, по умолчанию 1).",
        "gamma" => "Яркость и гамма картинки (15 — стандарт игры, выше — светлее).",
        "sync_interval" => "Делитель вертикальной синхронизации (работает при отключённом лимите FPS).",
        "shadow_rendering" => "Каскады теней солнца: все, ближние (2), 1 каскад или выкл. Применяется прямо в игре.",
        "sun_shadow_tile_cap" => "Максимальное разрешение одного каскада теней солнца.",
        "mirror_render_scale_cap" => "Ограничение разрешения отражений в зеркалах.",
        "rain_fix" => "Исправление дождя поверх лаунчера. Сюжетные миссии и катсцены сохраняют свою погоду.",
        "lighting_preset" => "Живой баланс освещения Pascal (применяется за 1 кадр): «День / Интерьер» убирает темноту в помещениях, «Ночь / Контраст» углубляет ночные тени и гасит засветы отражений.",
        "reflection_quality" => "Качество отражений (применяется после перезапуска, чтобы избежать кубиков и сбоя буферов на GTX 10).",
        "global_illumination_quality" => "Качество глобального освещения сцены.",
        "grass_lod" => "Множитель дальности отрисовки травы.",
        "lod_scale" => "Множитель дальности детализации объектов (меньше — ниже нагрузка на CPU).",
        "small_cull_threshold" => "Порог отсечения мелких деталей (выше — меньше лишних draw calls вдали).",
        "shadow_soft_shadows" => "Качество фильтрации мягких теней.",
        "ssro_sample_count" => "Количество выборок экранных отражений и затенения (1–8).",
        "tree_tessellation_enabled" => "Тесселяция геометрии стволов и крон деревьев.",
        "water_reflection_res_x" => "Горизонтальное разрешение карты отражений на воде.",
        "water_reflection_res_y" => "Вертикальное разрешение карты отражений на воде.",
        "water_reflection_ssr" => "Отражения в экранном пространстве (SSR) на поверхности воды.",
        "manual_mip_bias" => "Ручное смещение резкости текстур (< 0 чётче, > 0 мягче).",
        _ => fallback,
    }
}

fn value_ru(text: &str) -> String {
    match text {
        "default" => "По умолчанию".to_owned(),
        "day / indoor" => "День / Интерьер".to_owned(),
        "night / contrast" => "Ночь / Контраст".to_owned(),
        "off" => "Выкл.".to_owned(),
        "on" => "Вкл.".to_owned(),
        "low" => "Низкое".to_owned(),
        "medium" => "Среднее".to_owned(),
        "high" => "Высокое".to_owned(),
        "ultra" => "Ультра".to_owned(),
        "all" => "Все".to_owned(),
        "near" => "Ближние (2)".to_owned(),
        "close" => "1 каскад".to_owned(),
        "full" => "Полное".to_owned(),
        "1 level down" => "-1 уровень".to_owned(),
        "2 levels down" => "-2 уровня".to_owned(),
        "3 levels down" => "-3 уровня".to_owned(),
        "borderless" => "Без рамки".to_owned(),
        "windowed" => "В окне".to_owned(),
        "native" => "Нативное".to_owned(),
        "ultra quality" => "Ультра кач.".to_owned(),
        "quality" => "Качество".to_owned(),
        "balanced" => "Баланс".to_owned(),
        "performance" => "Производ.".to_owned(),
        "ultra performance" => "Ультра произв.".to_owned(),
        "fsr" => "FSR".to_owned(),
        "dlss" => "DLSS".to_owned(),
        "xess" => "XeSS".to_owned(),
        "mvfg" => "MVFG".to_owned(),
        "Game Default (TAAU)" => "Стандарт (TAAU)".to_owned(),
        "stock" => "Стандарт".to_owned(),
        "title" => "По игре".to_owned(),
        "auto (1.5s)" => "Авто (1.5с)".to_owned(),
        _ => {
            if let Some(inner) = text.strip_prefix("default (").and_then(|s| s.strip_suffix(')')) {
                let inner_ru = match inner {
                    "on" => "вкл",
                    "off" => "выкл",
                    "all" => "все",
                    "full" => "полное",
                    "borderless" => "без рамки",
                    "launcher" => "лаунчер",
                    "performance" => "произв.",
                    "DLSS where the card has it, else FSR" => "DLSS/FSR",
                    other => other,
                };
                format!("Авто ({inner_ru})")
            } else if let Some(inner) = text.strip_prefix("title (").and_then(|s| s.strip_suffix(')')) {
                format!("Игра ({})", value_ru(inner))
            } else {
                text.to_owned()
            }
        }
    }
}

fn is_toggle_setting(def: &larp_game::settings::Setting) -> bool {
    def.choices.len() == 2 && def.choices[0].text == "off" && def.choices[1].text == "on"
}

fn is_slider_setting(key: &str) -> bool {
    matches!(
        key,
        "upscaler_sharpening"
            | "draw_scale"
            | "crowd_density"
            | "traffic_density"
            | "gamma"
            | "grass_lod"
            | "lod_scale"
            | "small_cull_threshold"
            | "motion_blur_limit"
            | "motion_blur_scale"
            | "manual_mip_bias"
            | "sharpen_intensity"
    )
}

fn slider_fraction(opt: &Opt, pick: Pick) -> f32 {
    let n = opt.def.choices.len();
    if n <= 1 {
        return 0.0;
    }
    match pick {
        Some(i) => (i as f32) / ((n - 1) as f32),
        None => {
            if let Some(v) = opt.title {
                let nearest = opt
                    .def
                    .choices
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| (a.value - v).abs().total_cmp(&(b.value - v).abs()))
                    .map_or(0, |(i, _)| i);
                (nearest as f32) / ((n - 1) as f32)
            } else {
                0.5
            }
        }
    }
}

fn toggle_is_on(opt: &Opt, pick: Pick) -> bool {
    if let Some((_, v)) = opt.env {
        return v >= 0.5;
    }
    match pick {
        Some(i) => opt.def.choices[i].value >= 0.5,
        None => match opt.def.target.layer_default() {
            Some("on") => true,
            Some("off") => false,
            _ => opt.title.is_some_and(|v| v >= 0.5),
        },
    }
}

// ---------------------------------------------------------------------------
// Controls page
// ---------------------------------------------------------------------------

fn control_binding(i: usize) -> (&'static str, &'static str, &'static str, &'static str) {
    let m = mnk::CONTROLS[i];
    (m.key, m.label, m.default_text, m.about)
}

fn capture_rebind(active: bool) {
    mnk::set_capturing_rebind(active);
}

fn capture_mouse_key() -> Option<u8> {
    mnk::take_rebind_mouse_vk()
}

fn set_control_binding(key: &str, vk: Option<u8>) -> Result<std::path::PathBuf, String> {
    mnk::set_binding(key, vk)
}

#[derive(Clone, Copy, Debug)]
enum ControlRow {
    AimSensitivity,
    StickSensitivity,
    InvertY,
    SprintMode,
    KeyboardDriving,
    VehicleAutoCenter,
    NativeActions,
    WheelWeaponSwitch,
    PromptStyle,
    Bind(usize),
    ResetDefaults,
}

fn control_rows() -> Vec<ControlRow> {
    let mut rows = vec![
        ControlRow::AimSensitivity,
        ControlRow::StickSensitivity,
        ControlRow::InvertY,
        ControlRow::SprintMode,
        ControlRow::KeyboardDriving,
        ControlRow::VehicleAutoCenter,
        ControlRow::NativeActions,
        ControlRow::WheelWeaponSwitch,
        ControlRow::PromptStyle,
    ];
    for i in 0..mnk::CONTROLS.len() {
        rows.push(ControlRow::Bind(i));
    }
    rows.push(ControlRow::ResetDefaults);
    rows
}

fn nearest_idx(steps: &[f32], cur: f32) -> usize {
    steps
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - cur).abs().total_cmp(&(*b - cur).abs()))
        .map_or(0, |(i, _)| i)
}

#[derive(Clone, Copy, Debug)]
struct Rebind {
    control_idx: usize,
    wait_release: bool,
}

#[derive(Default)]
pub(super) struct Menu {
    // A reset changes hundreds of placed resources. Keep only the final
    // selection until close. Indices refer to the immutable option table.
    staged: Vec<usize>,
    open: bool,
    page: usize,
    cursor: [usize; PAGE_COUNT],
    top: [usize; PAGE_COUNT],
    hover_row: Option<usize>,
    hover_tab: Option<usize>,
    hover_preset: Option<usize>,
    close_hovered: bool,
    edit: Option<usize>,
    rebind: Option<Rebind>,
    rebind_swallow: bool,
    held: u32,
    repeat: Option<(u32, Instant)>,
    swallow: bool,
    note: Option<String>,
}

fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

fn hidden(def: &larp_game::settings::Setting, index: usize) -> bool {
    matches!(def.target, Target::UpscalerScale)
        && pick(index).is_some_and(|i| def.choices[i].value == 1.0)
        && !larp_gpu::dlss::native_available()
}

fn step_choice(def: &larp_game::settings::Setting, from: usize, step: usize, n: usize) -> usize {
    let mut at = from;
    for _ in 0..n {
        at = (at + step) % n;
        if !hidden(def, at) {
            break;
        }
    }
    at
}

fn ensure_visible(s: &mut State, page: usize, list_len: usize) {
    if list_len == 0 {
        s.menu.cursor[page] = 0;
        s.menu.top[page] = 0;
        return;
    }
    let at = s.menu.cursor[page].min(list_len - 1);
    s.menu.cursor[page] = at;
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
    let max_top = list_len.saturating_sub(VISIBLE);
    if *top > max_top {
        *top = max_top;
    }
}

pub fn input(held: u32, anything: bool) -> bool {
    input_with_keys(held, anything, &[])
}

pub(crate) fn input_with_pad_ids(held: u32, anything: bool, raw_vks: &[u8], _ids: [u64; BACK_PADS]) -> (bool, u32) {
    let folded = (held & !BACK_SOURCES) | if held & BACK_SOURCES != 0 { BACK } else { 0 };
    let taken = input_with_keys(folded, anything, raw_vks);
    (taken, if taken { held & (TOGGLE | BACK_SOURCES) } else { 0 })
}

pub fn input_with_keys(held: u32, anything: bool, raw_vks: &[u8]) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };

    if s.menu.open
        && let Some(mut rb) = s.menu.rebind
    {
        if rb.wait_release {
            capture_rebind(false);
            let _ = capture_mouse_key();
            if (held & CONFIRM) == 0 && raw_vks.is_empty() {
                rb.wait_release = false;
                s.menu.rebind = Some(rb);
                capture_rebind(true);
            }
            s.menu.held = held;
            return true;
        }
        let is_modifier = |vk: u8| matches!(vk, 0x10..=0x12 | 0xA0..=0xA5);
        let key_vk = capture_mouse_key()
            .or_else(|| raw_vks.iter().copied().find(|&vk| vk != 0 && !is_modifier(vk)))
            .or_else(|| raw_vks.iter().copied().find(|&vk| vk != 0));
        if let Some(vk) = key_vk {
            capture_rebind(false);
            if vk == 0x79 /* VK_F10 */ {
                close(s);
                s.menu.held = held;
                return true;
            }
            s.menu.rebind = None;
            s.menu.rebind_swallow = true;
            let (key, label, _, _) = control_binding(rb.control_idx);
            let en = is_english();
            if vk == 0x1B /* Esc */ {
                s.menu.note = Some(if en { "Rebind cancelled." } else { "Переназначение отменено." }.to_owned());
            } else if vk == 0x2E /* Delete */ {
                s.menu.note = Some(match set_control_binding(key, None) {
                    Ok(_) => if en { format!("Cleared binding for '{label}'.") } else { format!("Клавиша «{label}» очищена.") },
                    Err(e) => if en { format!("Failed to clear {label} ({e}).") } else { format!("Не удалось очистить {label} ({e}).") },
                });
            } else {
                let name = mnk::vk_name(vk);
                s.menu.note = Some(match set_control_binding(key, Some(vk)) {
                    Ok(_) => if en { format!("Bound: {label} -> {name}.") } else { format!("Назначено: {label} → {name}.") },
                    Err(e) => if en { format!("Failed to bind {label} -> {name} ({e}).") } else { format!("Не удалось назначить {label} → {name} ({e}).") },
                });
            }
            show(s);
        }
        s.menu.held = held;
        return true;
    }

    if s.menu.open && s.menu.rebind_swallow {
        let _ = mnk::take_rebind_mouse_vk();
        if raw_vks.is_empty() && held == 0 {
            s.menu.rebind_swallow = false;
        }
        s.menu.held = held;
        return true;
    }

    let pressed = held & !s.menu.held;
    s.menu.held = held;
    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        change(s, o, Some(usize::from(!crate::firstperson::on())));
        if s.menu.open {
            show(s);
        }
    }
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            close(s);
        } else {
            s.menu.open = true;
            s.menu.hover_row = None;
            s.menu.hover_tab = None;
            s.menu.hover_preset = None;
            s.menu.close_hovered = false;
            s.menu.swallow = false;
            show(s);
        }
        return true;
    }
    if !s.menu.open {
        if s.menu.swallow && anything {
            return true;
        }
        s.menu.swallow = false;
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    true
}

fn stage(menu: &mut Menu, index: usize) {
    if !menu.staged.contains(&index) {
        menu.staged.push(index);
    }
}

// A previous close may still be waiting for the manager. Never let an
// older queued value win when a second close restores the running value.
fn stage_block(opt: &mut Opt) -> bool {
    opt.queued = (opt.wanted != opt.running).then_some(opt.wanted);
    opt.queued.is_some()
}

fn commit_staged(s: &mut State) {
    let mut queued = false;
    for index in s.menu.staged.drain(..) {
        let opt = &mut s.opts[index];
        if opt.env.is_some() || matches!(opt.when(s.live), When::Start(_)) {
            continue;
        }
        if opt.def.target.in_block() {
            queued |= stage_block(opt);
        } else if opt.wanted != opt.running {
            opt.running = opt.wanted;
            super::ours(opt.def.target, opt.running.map(|i| opt.def.choices[i].value));
        }
    }
    if queued {
        larp_gpu::ambient::reset_sky();
        larp_gpu::mips::request_retrim();
        QUEUED.store(true, std::sync::atomic::Ordering::Release);
    }
}

fn close(s: &mut State) {
    commit_staged(s);
    capture_rebind(false);
    s.menu.open = false;
    s.menu.hover_row = None;
    s.menu.hover_tab = None;
    s.menu.hover_preset = None;
    s.menu.close_hovered = false;
    s.menu.edit = None;
    s.menu.rebind = None;
    s.menu.rebind_swallow = false;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = true;
    overlay::hide();
}

// ---------------------------------------------------------------------------
// Mouse support wired to Prototype A exact hit regions
// ---------------------------------------------------------------------------

fn client_norm(hwnd: *mut std::ffi::c_void, lparam: isize) -> Option<(f32, f32)> {
    let mut rect = RECT::default();
    // SAFETY: plain Win32 query on the window thread.
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let w = (rect.right - rect.left).max(1) as f32;
    let h = (rect.bottom - rect.top).max(1) as f32;
    let x = (lparam & 0xFFFF) as i16 as f32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
    Some(((x / w).clamp(0.0, 1.0), (y / h).clamp(0.0, 1.0)))
}

fn page_len(s: &State, page: usize) -> usize {
    if page == CONTROLS_PAGE {
        control_rows().len()
    } else {
        page_opts(s, page).len()
    }
}

/// Handles Win32 mouse messages while the Prototype A F10 menu is open.
pub(crate) fn on_window_mouse(
    hwnd: *mut std::ffi::c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> Option<isize> {
    if message == WM_SETCURSOR {
        if (lparam & 0xFFFF) as u32 == HTCLIENT {
            // SAFETY: plain Win32 system arrow cursor on window thread.
            unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
            return Some(1);
        }
        return None;
    }
    if !matches!(
        message,
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MOUSEWHEEL
    ) {
        return None;
    }

    let mut guard = state();
    let s = guard.as_mut()?;
    if !s.menu.open || s.menu.rebind.is_some() {
        return None;
    }

    if message == WM_MOUSEWHEEL {
        let delta = i32::from((wparam >> 16) as u16 as i16);
        if delta == 0 {
            return Some(0);
        }
        let page = s.menu.page;
        let total = page_len(s, page);
        if total == 0 {
            return Some(0);
        }
        s.menu.edit = None;
        let step = 3usize;
        let max_top = total.saturating_sub(VISIBLE);
        if delta > 0 {
            s.menu.top[page] = s.menu.top[page].saturating_sub(step);
            s.menu.cursor[page] = s.menu.cursor[page].saturating_sub(step);
        } else {
            s.menu.top[page] = (s.menu.top[page] + step).min(max_top);
            s.menu.cursor[page] = (s.menu.cursor[page] + step).min(total - 1);
        }
        ensure_visible(s, page, total);
        show(s);
        return Some(0);
    }

    let (nx, ny) = client_norm(hwnd, lparam)?;
    let Some(hit) = overlay::menu_hit(nx, ny) else {
        return Some(0);
    };

    match message {
        WM_MOUSEMOVE => {
            let (mut hr, mut ht, mut hp, mut hc) = (None, None, None, false);
            match hit {
                MenuHit::Close => hc = true,
                MenuHit::Tab(i) => ht = Some(i),
                MenuHit::Preset(i) => hp = Some(i),
                MenuHit::Row { idx, .. } => hr = Some(idx),
                MenuHit::Outside | MenuHit::Chrome => {}
            }
            if s.menu.hover_row != hr
                || s.menu.hover_tab != ht
                || s.menu.hover_preset != hp
                || s.menu.close_hovered != hc
            {
                s.menu.hover_row = hr;
                s.menu.hover_tab = ht;
                s.menu.hover_preset = hp;
                s.menu.close_hovered = hc;
                show(s);
            }
            Some(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            let lmb = message == WM_LBUTTONDOWN;
            match hit {
                MenuHit::Outside => {
                    if s.menu.edit.is_some() {
                        s.menu.edit = None;
                        show(s);
                    } else {
                        close(s);
                    }
                }
                MenuHit::Close => {
                    close(s);
                }
                MenuHit::Tab(tab) if lmb => {
                    if s.menu.page != tab {
                        s.menu.page = tab;
                        s.menu.edit = None;
                        s.menu.hover_row = None;
                        s.menu.hover_preset = None;
                        s.menu.note = None;
                        show(s);
                    }
                }
                MenuHit::Preset(i) if lmb => {
                    s.menu.edit = None;
                    apply_preset(s, GraphicsPreset::from_index(i));
                    show(s);
                }
                MenuHit::Row { idx, zone } => {
                    let page = s.menu.page;
                    let total = page_len(s, page);
                    if idx < total {
                        s.menu.cursor[page] = idx;
                        s.menu.hover_row = Some(idx);
                        s.menu.edit = None;
                        s.menu.note = None;
                        mouse_activate_row(s, page, idx, zone, lmb);
                        if s.menu.open {
                            show(s);
                        }
                    }
                }
                _ => {
                    if !lmb {
                        if s.menu.edit.is_some() {
                            s.menu.edit = None;
                            show(s);
                        } else {
                            close(s);
                        }
                    }
                }
            }
            Some(0)
        }
        _ => None,
    }
}

fn mouse_activate_row(s: &mut State, page: usize, idx: usize, zone: RowZone, lmb: bool) {
    let forward = match zone {
        RowZone::StepPrev => false,
        RowZone::StepNext => true,
        _ => lmb,
    };

    let en = is_english();
    if page == CONTROLS_PAGE {
        let list = control_rows();
        let Some(&row) = list.get(idx) else { return };
        if !mnk::enabled() {
            s.menu.note = Some(if en {
                "Mouse & keyboard are disabled (Enabled=0 in bindings.ini)."
            } else {
                "Мышь и клавиатура отключены (Enabled=0 в bindings.ini)."
            }.to_owned());
            return;
        }
        match row {
            ControlRow::Bind(i) => {
                if lmb {
                    s.menu.rebind = Some(Rebind { control_idx: i, wait_release: true });
                }
            }
            ControlRow::ResetDefaults => {
                if lmb {
                    s.menu.note = Some(match mnk::reset_defaults() {
                        Ok(_) => if en { "Controls reset to defaults." } else { "Управление сброшено к значениям по умолчанию." }.to_owned(),
                        Err(e) => if en { format!("Failed to reset bindings.ini ({e}).") } else { format!("Ошибка сброса bindings.ini ({e}).") },
                    });
                }
            }
            _ => {
                let n = control_choice_count(row).max(1);
                let next = match zone {
                    RowZone::Slider(frac) if lmb => {
                        ((frac.clamp(0.0, 1.0) * (n - 1) as f32).round() as usize).min(n - 1)
                    }
                    _ => {
                        let cur = control_current_idx(row);
                        if forward { (cur + 1) % n } else { (cur + n - 1) % n }
                    }
                };
                apply_control_choice(s, row, next);
            }
        }
        return;
    }

    let list = page_opts(s, page);
    let Some(&o) = list.get(idx) else { return };
    if let Some(var) = s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
        s.menu.note = Some(if en {
            format!("Locked by environment variable {var}: cannot change here.")
        } else {
            format!("Зафиксировано переменной {var}: изменить здесь нельзя.")
        });
        return;
    }
    let def = s.opts[o].def;
    if let RowZone::Slider(frac) = zone
        && lmb
        && !def.choices.is_empty()
    {
        let c_idx = ((frac.clamp(0.0, 1.0) * (def.choices.len() - 1) as f32).round() as usize)
            .min(def.choices.len() - 1);
        change(s, o, Some(c_idx));
        return;
    }
    if is_toggle_setting(def) && matches!(zone, RowZone::Whole) {
        let on = toggle_is_on(&s.opts[o], s.opts[o].wanted);
        change(s, o, Some(usize::from(!on)));
        return;
    }
    let n = def.choices.len() + 1;
    let cur = index(s.opts[o].wanted);
    let step = if forward { 1 } else { n - 1 };
    let next = step_choice(def, cur, step, n);
    if !hidden(def, next) {
        change(s, o, pick(next));
    }
}

// ---------------------------------------------------------------------------
// Controls page actions & views
// ---------------------------------------------------------------------------

fn control_choice_count(row: ControlRow) -> usize {
    match row {
        ControlRow::AimSensitivity => AIM_SENS_STEPS.len(),
        ControlRow::StickSensitivity => STICK_SENS_STEPS.len(),
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::WheelWeaponSwitch => 2,
        ControlRow::SprintMode => mnk::SprintMode::ALL.len(),
        ControlRow::VehicleAutoCenter => 3,
        ControlRow::PromptStyle => mnk::PromptMode::ALL.len(),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_current_idx(row: ControlRow) -> usize {
    match row {
        ControlRow::AimSensitivity => nearest_idx(AIM_SENS_STEPS, mnk::aim_sensitivity()),
        ControlRow::StickSensitivity => nearest_idx(STICK_SENS_STEPS, mnk::stick_sensitivity()),
        ControlRow::InvertY => usize::from(mnk::invert_y()),
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .iter()
            .position(|&m| m == mnk::sprint_mode())
            .unwrap_or(0),
        ControlRow::KeyboardDriving => usize::from(mnk::keyboard_driving_setting()),
        ControlRow::VehicleAutoCenter => match mnk::vehicle_auto_center_mode() {
            AutoCenterMode::Off => 0,
            AutoCenterMode::Auto => 1,
            AutoCenterMode::On => 2,
        },
        ControlRow::NativeActions => usize::from(mnk::native_actions_enabled()),
        ControlRow::WheelWeaponSwitch => usize::from(mnk::wheel_weapon_switch_enabled()),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .iter()
            .position(|&m| m == mnk::prompt_mode())
            .unwrap_or(0),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_choice_text(row: ControlRow, idx: usize, en: bool) -> String {
    match row {
        ControlRow::AimSensitivity => format!("{:.4}", AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)]),
        ControlRow::StickSensitivity => format!("{:.3}", STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)]),
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::WheelWeaponSwitch => if en {
            if idx != 0 { "On" } else { "Off" }
        } else {
            if idx != 0 { "Вкл." } else { "Выкл." }
        }
        .to_owned(),
        ControlRow::SprintMode => mnk::SprintMode::ALL.get(idx).copied().unwrap_or_default().as_str().to_owned(),
        ControlRow::VehicleAutoCenter => if en {
            match idx {
                0 => "Off",
                1 => "Auto (1.5s)",
                _ => "On",
            }
        } else {
            match idx {
                0 => "Выкл.",
                1 => "Авто (1.5с)",
                _ => "Вкл.",
            }
        }
        .to_owned(),
        ControlRow::PromptStyle => mnk::PromptMode::ALL.get(idx).copied().unwrap_or_default().as_str().to_owned(),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => String::new(),
    }
}

fn apply_control_choice(s: &mut State, row: ControlRow, idx: usize) {
    let en = is_english();
    let on_off = |on: bool| if en { if on { "On" } else { "Off" } } else { if on { "Вкл." } else { "Выкл." } };
    let res = match row {
        ControlRow::AimSensitivity => {
            let v = AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)];
            mnk::set_aim_sensitivity(v).map(|_| {
                if en { format!("Aim sensitivity -> {v:.4}") } else { format!("Чувствительность прицела → {v:.4}") }
            })
        }
        ControlRow::StickSensitivity => {
            let v = STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)];
            mnk::set_stick_sensitivity(v).map(|_| {
                if en { format!("Wheel stick speed -> {v:.3}") } else { format!("Скорость мыши в колесе → {v:.3}") }
            })
        }
        ControlRow::InvertY => {
            let on = idx != 0;
            mnk::set_invert_y(on).map(|_| {
                if en { format!("Invert Y -> {}", on_off(on)) } else { format!("Инверсия Y → {}", on_off(on)) }
            })
        }
        ControlRow::SprintMode => {
            let mode = mnk::SprintMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_sprint_mode(mode).map(|_| {
                if en { format!("Sprint mode -> {}", mode.as_str()) } else { format!("Режим спринта → {}", mode.as_str()) }
            })
        }
        ControlRow::KeyboardDriving => {
            let on = idx != 0;
            mnk::set_keyboard_driving(on).map(|_| {
                if en { format!("Keyboard driving -> {}", on_off(on)) } else { format!("Вождение с клавиатуры → {}", on_off(on)) }
            })
        }
        ControlRow::VehicleAutoCenter => {
            let mode = match idx {
                0 => AutoCenterMode::Off,
                1 => AutoCenterMode::Auto,
                _ => AutoCenterMode::On,
            };
            mnk::set_vehicle_auto_center_mode(mode).map(|_| {
                if en { format!("Vehicle auto-center -> {}", mode.as_str()) } else { format!("Автоцентр камеры → {}", mode.as_str()) }
            })
        }
        ControlRow::NativeActions => {
            let on = idx != 0;
            mnk::set_native_actions_enabled(on).map(|_| {
                if en { format!("PC native actions -> {}", on_off(on)) } else { format!("ПК-действия → {}", on_off(on)) }
            })
        }
        ControlRow::WheelWeaponSwitch => {
            let on = idx != 0;
            mnk::set_wheel_weapon_switch_enabled(on).map(|_| {
                if en { format!("Wheel weapon switch -> {}", on_off(on)) } else { format!("Колесо для оружия → {}", on_off(on)) }
            })
        }
        ControlRow::PromptStyle => {
            let mode = mnk::PromptMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_prompt_mode(mode).map(|_| {
                if en {
                    format!("Button prompts -> {} (after restart)", mode.as_str())
                } else {
                    format!("Иконки кнопок → {} (после перезапуска)", mode.as_str())
                }
            })
        }
        ControlRow::Bind(_) | ControlRow::ResetDefaults => return,
    };
    s.menu.note = Some(match res {
        Ok(msg) => msg,
        Err(e) => if en {
            format!("Failed to save bindings.ini ({e}).")
        } else {
            format!("Ошибка сохранения bindings.ini ({e}).")
        },
    });
}

fn act_on_controls(s: &mut State, act: u32) {
    let list = control_rows();
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let Some(&row) = list.get(at) else { return };
    s.menu.note = None;

    if let Some(e) = s.menu.edit {
        let n = control_choice_count(row).max(1);
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            apply_control_choice(s, row, e);
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }

    if act & UP != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (s.menu.page + PAGE_COUNT - 1) % PAGE_COUNT;
        s.menu.hover_row = None;
        s.menu.hover_preset = None;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (s.menu.page + 1) % PAGE_COUNT;
        s.menu.hover_row = None;
        s.menu.hover_preset = None;
    } else if act & CONFIRM != 0 {
        let en = is_english();
        if !mnk::enabled() {
            s.menu.note = Some(if en {
                "Mouse & keyboard are disabled (Enabled=0 in bindings.ini)."
            } else {
                "Мышь и клавиатура отключены (Enabled=0 в bindings.ini)."
            }.to_owned());
            return;
        }
        match row {
            ControlRow::Bind(i) => {
                s.menu.rebind = Some(Rebind { control_idx: i, wait_release: true });
                return;
            }
            ControlRow::ResetDefaults => {
                s.menu.note = Some(match mnk::reset_defaults() {
                    Ok(_) => if en { "Controls reset to defaults." } else { "Управление сброшено к значениям по умолчанию." }.to_owned(),
                    Err(e) => if en { format!("Failed to reset bindings.ini ({e}).") } else { format!("Ошибка сброса bindings.ini ({e}).") },
                });
            }
            _ => s.menu.edit = Some(control_current_idx(row)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }

    let page = s.menu.page;
    let total = page_len(s, page);
    ensure_visible(s, page, total);
}

fn act_on(s: &mut State, act: u32) {
    let page = s.menu.page;
    if page == CONTROLS_PAGE {
        act_on_controls(s, act);
        return;
    }
    let list = page_opts(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    s.menu.note = None;

    if let Some(e) = s.menu.edit {
        let def = s.opts[o].def;
        let n = def.choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some(step_choice(def, e, n - 1, n));
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some(step_choice(def, e, 1, n));
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            if !hidden(def, e) {
                change(s, o, pick(e));
            }
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }

    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_COUNT - 1) % PAGE_COUNT;
        s.menu.hover_row = None;
        s.menu.hover_preset = None;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_COUNT;
        s.menu.hover_row = None;
        s.menu.hover_preset = None;
    } else if act & CONFIRM != 0 {
        match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            Some(var) => {
                s.menu.note = Some(if is_english() {
                    format!("Locked by environment variable {var}: cannot change here.")
                } else {
                    format!("Зафиксировано переменной {var}: изменить здесь нельзя.")
                })
            }
            None => {
                let opt = &s.opts[o];
                let current = index(opt.wanted);
                s.menu.edit = Some(if hidden(opt.def, current) {
                    index(opt.def.choices.iter().position(|c| c.text == "quality"))
                } else {
                    current
                });
            }
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }

    let page = s.menu.page;
    let total = page_len(s, page);
    ensure_visible(s, page, total);
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    if is_preset_key(def.key) {
        if s.preset == GraphicsPreset::Custom {
            let _ = save_custom_snapshot(&s.custom_path, &s.opts);
        } else {
            s.preset_modified = true;
        }
    }
    let opt = &mut s.opts[o];
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if w == When::Reset || s.menu.staged.contains(&o) => {
            stage(&mut s.menu, o);
            "on F10 close".to_owned()
        }
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

// ---------------------------------------------------------------------------
// Prototype A declarative MenuView builder
// ---------------------------------------------------------------------------

fn control_row_meta(r: ControlRow, en: bool) -> (&'static str, &'static str, bool) {
    if en {
        return match r {
            ControlRow::AimSensitivity => (
                "Aim Sensitivity",
                "1:1 native mouse aim sensitivity. Press [ and ] to adjust live in-game.",
                false,
            ),
            ControlRow::StickSensitivity => (
                "Wheel Stick Speed",
                "Right-stick emulation speed inside weapon wheel and radial menus.",
                false,
            ),
            ControlRow::InvertY => (
                "Invert Y Axis",
                "Invert vertical mouse camera look.",
                false,
            ),
            ControlRow::SprintMode => (
                "Sprint Mode",
                "Auto-sprint mode: tap (tap A), holda (hold A), click/hold (LS).",
                false,
            ),
            ControlRow::KeyboardDriving => (
                "Keyboard Driving",
                "W/S gas/brake, Shift/Ctrl pitch, Space handbrake, Q/E yaw. Toggle with F5.",
                false,
            ),
            ControlRow::VehicleAutoCenter => (
                "Vehicle Camera Auto-Center",
                "Follow camera behind vehicles: auto (1.5s pause after mouse), off, or default. Toggle with F8.",
                !crate::vehicle::auto_center_hook_active(),
            ),
            ControlRow::NativeActions => (
                "GTA VI PC Actions",
                "H headlights, G throw grenade, X shoulder swap, Ctrl dive, RMB drive-by aim.",
                false,
            ),
            ControlRow::WheelWeaponSwitch => (
                "Mouse Wheel Weapon Switch",
                "Scroll wheel cycles weapons on foot and radial wheel slots (map zoom untouched).",
                false,
            ),
            ControlRow::PromptStyle => (
                "Button Prompt Icons",
                "HUD prompt style: auto (PC keys from bindings.ini), keys, xbox, or playstation.",
                true,
            ),
            ControlRow::Bind(i) => {
                let m = mnk::CONTROLS[i];
                (m.label, m.about, false)
            }
            ControlRow::ResetDefaults => (
                "Reset Controls",
                "Restore default mouse, keyboard, and keybinding layout in bindings.ini.",
                false,
            ),
        };
    }
    match r {
        ControlRow::AimSensitivity => (
            "Чувствительность прицела",
            "Нативная чувствительность мыши 1:1. Клавиши [ и ] меняют прямо в игре.",
            false,
        ),
        ControlRow::StickSensitivity => (
            "Скорость мыши в колесе",
            "Скорость эмуляции правого стика в колесе оружия и меню.",
            false,
        ),
        ControlRow::InvertY => (
            "Инверсия оси Y",
            "Инвертировать вертикальное движение камеры мышью.",
            false,
        ),
        ControlRow::SprintMode => (
            "Режим спринта",
            "Авто-спринт: tap (нажатия A), holda (удержание A), click/hold (LS).",
            false,
        ),
        ControlRow::KeyboardDriving => (
            "Вождение с клавиатуры",
            "W/S газ/тормоз, Shift/Ctrl наклон, Пробел ручник, Q/E рыскание. F5 переключает.",
            false,
        ),
        ControlRow::VehicleAutoCenter => (
            "Автоцентр камеры в авто",
            "Камера за машиной: авто (пауза 1.5с после мыши), выкл или стандарт. F8 в игре.",
            !crate::vehicle::auto_center_hook_active(),
        ),
        ControlRow::NativeActions => (
            "ПК-действия GTA VI",
            "H фары, G бросок гранаты, X плечо, Ctrl нырок, ПКМ прицел из машины.",
            false,
        ),
        ControlRow::WheelWeaponSwitch => (
            "Колесо мыши для оружия",
            "Колесо мыши листает оружие пешком и слоты в колесе оружия (карта не затронута).",
            false,
        ),
        ControlRow::PromptStyle => (
            "Иконки подсказок",
            "Стиль иконок кнопок: auto (клавиши ПК из bindings.ini), keys, xbox или playstation.",
            true,
        ),
        ControlRow::Bind(i) => {
            let m = mnk::CONTROLS[i];
            (m.label, m.about, false)
        }
        ControlRow::ResetDefaults => (
            "Сбросить управление",
            "Вернуть стандартные настройки мыши, клавиатуры и раскладки в bindings.ini.",
            false,
        ),
    }
}

fn build_controls_view(s: &State) -> MenuView {
    let en = is_english();
    let list = control_rows();
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let top = s.menu.top[CONTROLS_PAGE];

    let mut rows = Vec::with_capacity(VISIBLE);
    for slot in 0..VISIBLE {
        let Some(&item) = list.get(top + slot) else { break };
        let idx = top + slot;
        let selected = idx == at;
        let (label, _, restart_dot) = control_row_meta(item, en);
        let cur_idx = s.menu.edit.filter(|_| selected).unwrap_or_else(|| control_current_idx(item));
        let control = match item {
            ControlRow::AimSensitivity | ControlRow::StickSensitivity => {
                let n = control_choice_count(item).max(2);
                MenuControl::Slider {
                    fraction: cur_idx as f32 / (n - 1) as f32,
                    text: control_choice_text(item, cur_idx, en),
                }
            }
            ControlRow::InvertY
            | ControlRow::KeyboardDriving
            | ControlRow::NativeActions
            | ControlRow::WheelWeaponSwitch => MenuControl::Toggle {
                on: cur_idx != 0,
                label: if en {
                    if cur_idx != 0 { "On".into() } else { "Off".into() }
                } else {
                    if cur_idx != 0 { "Вкл.".into() } else { "Выкл.".into() }
                },
            },
            ControlRow::SprintMode | ControlRow::VehicleAutoCenter | ControlRow::PromptStyle => {
                MenuControl::Stepper {
                    text: control_choice_text(item, cur_idx, en),
                    editing: selected && s.menu.edit.is_some(),
                }
            }
            ControlRow::Bind(i) => {
                let listening = selected && s.menu.rebind.is_some();
                MenuControl::Action {
                    text: if listening {
                        if en { "Press a key...".into() } else { "Нажмите клавишу...".into() }
                    } else {
                        mnk::format_binding(mnk::CONTROLS[i].key)
                    },
                    listening,
                }
            }
            ControlRow::ResetDefaults => MenuControl::Action {
                text: if en { "Reset".into() } else { "Сбросить".into() },
                listening: false,
            },
        };
        rows.push(MenuRow {
            label: label.to_owned(),
            restart_dot,
            env_locked: false,
            control,
        });
    }

    let insp_idx = s.menu.hover_row.unwrap_or(at).min(list.len().saturating_sub(1));
    let (title, desc, restart) = list
        .get(insp_idx)
        .map_or((if en { "Controls" } else { "Управление" }, "", false), |&r| control_row_meta(r, en));
    let (status_text, status_tone) = if s.menu.rebind.is_some() {
        (
            if en {
                "Waiting for key (Esc: cancel, Del: clear)".into()
            } else {
                "Ожидание клавиши (Esc — отмена, Del — очистить)".into()
            },
            StatusTone::Restart,
        )
    } else if restart {
        (
            if en { "Requires restart".into() } else { "Требуется перезапуск".into() },
            StatusTone::Restart,
        )
    } else {
        (
            if en { "Applies immediately".into() } else { "Применяется сразу".into() },
            StatusTone::Live,
        )
    };

    let footer_hints = if s.menu.rebind.is_some() {
        if en {
            vec![
                ("Key / Mouse".into(), "Bind".into()),
                ("Del".into(), "Clear".into()),
                ("Esc".into(), "Cancel".into()),
            ]
        } else {
            vec![
                ("Клавиша / Мышь".into(), "Назначить".into()),
                ("Del".into(), "Очистить".into()),
                ("Esc".into(), "Отмена".into()),
            ]
        }
    } else if en {
        vec![
            ("LMB / RMB".into(), "Change".into()),
            ("Wheel".into(), "Scroll".into()),
            ("Esc / F10".into(), "Close".into()),
        ]
    } else {
        vec![
            ("ЛКМ / ПКМ".into(), "Изменить".into()),
            ("Колесо".into(), "Прокрутка".into()),
            ("Esc / F10".into(), "Закрыть".into()),
        ]
    };

    MenuView {
        tabs: tab_names(en).iter().map(|&t| t.to_owned()).collect(),
        active_tab: CONTROLS_PAGE,
        hovered_tab: s.menu.hover_tab,
        close_hovered: s.menu.close_hovered,
        presets: Vec::new(),
        rows,
        scroll_top: top,
        total_rows: list.len(),
        selected_row: at,
        hovered_row: s.menu.hover_row,
        inspector: MenuInspector {
            title: title.to_owned(),
            description: desc.to_owned(),
            status_text,
            status_tone,
            note: s.menu.note.clone(),
            custom_title: if en {
                "GTA V Layout · bindings-gtav.ini".to_owned()
            } else {
                "Раскладка GTA V · bindings-gtav.ini".to_owned()
            },
            custom_subtitle: if en {
                "F5 drive · F6 cursor · F8 auto-center · [ / ] sens".to_owned()
            } else {
                "F5 пешком · F6 курсор · F8 автоцентр · [ / ] sens".to_owned()
            },
        },
        footer_hints,
    }
}

fn show(s: &State) {
    let en = is_english();
    let page = s.menu.page;
    if page == CONTROLS_PAGE {
        overlay::show_menu(build_controls_view(s));
        return;
    }

    let list = page_opts(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];

    let presets = if page == 0 && has_preset_bar(s) {
        GraphicsPreset::ALL
            .iter()
            .enumerate()
            .map(|(i, &p)| {
                let mut label = p.pill_label(en).to_owned();
                if s.preset == p && s.preset_modified && p != GraphicsPreset::Custom {
                    label.push_str(" *");
                }
                PresetPill {
                    label,
                    active: s.preset == p,
                    hovered: s.menu.hover_preset == Some(i),
                    dot: p == GraphicsPreset::Custom,
                    special: p.is_special(),
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut rows = Vec::with_capacity(VISIBLE);
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else { break };
        let idx = top + slot;
        let selected = idx == at;
        let opt = &s.opts[o];
        let env_locked = opt.env.is_some();
        let editing = selected && s.menu.edit.is_some();
        let shown_pick = if editing {
            pick(s.menu.edit.unwrap())
        } else {
            opt.wanted
        };
        let when = opt.when(s.live);
        let restart_dot = !env_locked && matches!(when, When::Start(_));

        let control = if let Some((text, _)) = &opt.env {
            MenuControl::Stepper { text: value_text(text, en), editing: false }
        } else if is_toggle_setting(opt.def) && !editing {
            let on = toggle_is_on(opt, shown_pick);
            MenuControl::Toggle {
                on,
                label: if en {
                    if on { "On".into() } else { "Off".into() }
                } else {
                    if on { "Вкл.".into() } else { "Выкл.".into() }
                },
            }
        } else if is_slider_setting(opt.def.key) {
            MenuControl::Slider {
                fraction: slider_fraction(opt, shown_pick),
                text: value_text(&opt.text(shown_pick), en),
            }
        } else {
            MenuControl::Stepper {
                text: value_text(&opt.text(shown_pick), en),
                editing,
            }
        };

        rows.push(MenuRow {
            label: label_text(opt.def.key, opt.def.label, en).to_owned(),
            restart_dot,
            env_locked,
            control,
        });
    }

    // Right inspector: previews hovered preset pill first, else hovered/selected option!
    let custom_title = if en {
        "Custom profile saved".to_owned()
    } else {
        "Профиль «Свои настройки» сохранён".to_owned()
    };
    let inspector = if let Some(pi) = s.menu.hover_preset {
        let p = GraphicsPreset::from_index(pi);
        MenuInspector {
            title: p.title_text(en).to_owned(),
            description: p.about_text(en).to_owned(),
            status_text: if en {
                "Applies on F10 close · safe".to_owned()
            } else {
                "При закрытии F10 · безопасно".to_owned()
            },
            status_tone: StatusTone::Live,
            note: s.menu.note.clone(),
            custom_title,
            custom_subtitle: if en {
                "stored in settings-custom.ini".to_owned()
            } else {
                "отдельно в settings-custom.ini".to_owned()
            },
        }
    } else {
        let insp_idx = s.menu.hover_row.unwrap_or(at).min(list.len().saturating_sub(1));
        match list.get(insp_idx).map(|&o| &s.opts[o]) {
            Some(opt) => {
                let (status_text, status_tone, extra) = match (&opt.env, opt.def.env) {
                    (Some((text, _)), Some(var)) => (
                        if en {
                            format!("Env {var}={text}")
                        } else {
                            format!("Переменная {var}={text}")
                        },
                        StatusTone::Fixed,
                        if opt.def.target == Target::UpscalerScale {
                            super::ours_status(opt.def.target)
                        } else {
                            String::new()
                        },
                    ),
                    _ => {
                        let when = opt.when(s.live);
                        let (st, tone) = match when {
                            When::Now if s.menu.staged.iter().any(|&i| std::ptr::eq(&s.opts[i], opt)) => (
                                if en { "Applies on F10 close" } else { "При закрытии F10" }.to_owned(),
                                StatusTone::Live,
                            ),
                            When::Now => (
                                if en { "Applies immediately" } else { "Применяется сразу" }.to_owned(),
                                StatusTone::Live,
                            ),
                            When::Reset => (
                                if en { "Applies on F10 close" } else { "При закрытии F10" }.to_owned(),
                                StatusTone::Live,
                            ),
                            When::Start(_) => (
                                if en { "Requires restart" } else { "Требуется перезапуск" }.to_owned(),
                                StatusTone::Restart,
                            ),
                        };
                        let running = if opt.wanted != opt.running && matches!(when, When::Start(_)) {
                            if en {
                                format!("Active now: {}.", value_text(&opt.text(opt.running), true))
                            } else {
                                format!("Сейчас активно: {}.", value_text(&opt.text(opt.running), false))
                            }
                        } else {
                            super::ours_status(opt.def.target)
                        };
                        (st, tone, running)
                    }
                };
                let mut note = s.menu.note.clone().or_else(|| (!extra.is_empty()).then_some(extra));
                if s.manager.is_none() && opt.def.target.in_block() {
                    note = Some(if en {
                        "No settings hooks available for this build.".to_owned()
                    } else {
                        "Нет хуков настроек для этого билда.".to_owned()
                    });
                }
                MenuInspector {
                    title: label_text(opt.def.key, opt.def.label, en).to_owned(),
                    description: about_opt_text(opt.def.key, opt.def.about, en).to_owned(),
                    status_text,
                    status_tone,
                    note,
                    custom_title,
                    custom_subtitle: if en {
                        format!("Active: {} · settings-custom.ini", s.preset.pill_label(true))
                    } else {
                        format!("Активен: {} · settings-custom.ini", s.preset.pill_label(false))
                    },
                }
            }
            None => MenuInspector {
                title: if en { "Settings" } else { "Настройки" }.to_owned(),
                description: String::new(),
                status_text: String::new(),
                status_tone: StatusTone::Live,
                note: s.menu.note.clone(),
                custom_title,
                custom_subtitle: if en {
                    "stored in settings-custom.ini".to_owned()
                } else {
                    "отдельно в settings-custom.ini".to_owned()
                },
            },
        }
    };

    let footer_hints = if s.menu.edit.is_some() {
        if en {
            vec![
                ("<- / ->".into(), "Select".into()),
                ("Enter".into(), "Apply".into()),
                ("Esc".into(), "Cancel".into()),
            ]
        } else {
            vec![
                ("← / →".into(), "Выбрать".into()),
                ("Enter".into(), "Применить".into()),
                ("Esc".into(), "Отмена".into()),
            ]
        }
    } else if en {
        vec![
            ("LMB / RMB".into(), "Change".into()),
            ("Wheel".into(), "Scroll".into()),
            ("Esc / F10".into(), "Close".into()),
        ]
    } else {
        vec![
            ("ЛКМ / ПКМ".into(), "Изменить".into()),
            ("Колесо".into(), "Прокрутка".into()),
            ("Esc / F10".into(), "Закрыть".into()),
        ]
    };

    overlay::show_menu(MenuView {
        tabs: tab_names(en).iter().map(|&t| t.to_owned()).collect(),
        active_tab: page,
        hovered_tab: s.menu.hover_tab,
        close_hovered: s.menu.close_hovered,
        presets,
        rows,
        scroll_top: top,
        total_rows: list.len(),
        selected_row: at,
        hovered_row: s.menu.hover_row,
        inspector,
        footer_hints,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_game::settings::SETTINGS;

    #[test]
    fn closing_a_second_time_cancels_unconsumed_block_and_handles_default() {
        let def = SETTINGS.iter().find(|d| d.key == "draw_scale").unwrap();
        let original = parse(def, "40%").unwrap();
        let mut opt = Opt { def, wanted: None, running: original, queued: None, title: None, env: None };
        assert!(stage_block(&mut opt));
        assert_eq!(opt.queued, Some(None));
        opt.wanted = original;
        assert!(!stage_block(&mut opt));
        assert_eq!(opt.queued, None);
        let mut m = Menu::default();
        for index in [4, 1, 4, 4, 1] { stage(&mut m, index); }
        assert_eq!(m.staged, [4, 1]);
    }

    #[test]
    fn every_preset_key_is_safe_live_and_never_rt_or_async() {
        const FORBIDDEN: &[&str] = &[
            "bvh_quality",
            "rt_directional_shadows",
            "rt_local_shadows",
            "rt_lod_light_shadows",
            "rt_dynamic_shadows",
            "async_compute_enabled",
            "transfer_queues_enabled",
            "vrs_enabled",
            "map_msaa",
        ];
        for &key in PRESET_KEYS {
            let def = SETTINGS.iter().find(|s| s.key == key).expect(key);
            assert!(
                !FORBIDDEN.contains(&key),
                "preset key {key} must never touch dangerous RT/BVH/async/VRS fields!"
            );
            assert!(!matches!(def.when, When::Start(_)), "preset key {key} must apply live!");
            for &preset in &GraphicsPreset::ALL {
                if preset == GraphicsPreset::Custom {
                    continue;
                }
                let val = preset_value(preset, key);
                assert!(
                    parse(def, val).is_some(),
                    "invalid preset value {val:?} for {key} in {preset:?}"
                );
            }
        }
    }

    #[test]
    fn all_nine_presets_preserve_custom_snapshot_across_roundtrip() {
        let dir = std::env::temp_dir().join(format!("larp-preset9-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let ini_path = dir.join("settings.ini");
        let custom_path = dir.join("settings-custom.ini");
        let preset_path = dir.join("settings-preset.txt");

        let mut opts: Vec<Opt> = SETTINGS
            .iter()
            .map(|def| Opt {
                def,
                wanted: None,
                running: None,
                queued: None,
                title: None,
                env: None,
            })
            .collect();

        for (key, val) in [
            ("shadow_rendering", "all"),
            ("draw_scale", "20%"),
            ("crowd_density", "40%"),
            ("small_cull_threshold", "12"),
            ("water_reflection_ssr", "on"),
            ("upscaler_mode", "balanced"),
            ("bvh_quality", "low"),
        ] {
            let opt = opts.iter_mut().find(|o| o.def.key == key).unwrap();
            opt.wanted = parse(opt.def, val).unwrap();
        }
        save_custom_snapshot(&custom_path, &opts).unwrap();

        let mut st = State {
            path: ini_path,
            custom_path,
            preset_path,
            preset: GraphicsPreset::Custom,
            preset_modified: false,
            file: super::super::file::File::parse("[picture]\n[untested]\n"),
            opts,
            menu: Menu::default(),
            manager: None,
            live: true,
            applied: false,
        };

        let get = |s: &State, key: &str| -> String {
            let o = s.opts.iter().find(|o| o.def.key == key).unwrap();
            o.wanted.map_or("default".to_owned(), |i| o.def.choices[i].text.to_owned())
        };

        apply_preset(&mut st, GraphicsPreset::UltraLow);
        assert_eq!(get(&st, "shadow_rendering"), "off");
        assert_eq!(get(&st, "draw_scale"), "5%");
        assert_eq!(get(&st, "small_cull_threshold"), "4");
        assert_eq!(get(&st, "lod_scale"), "0.25");
        assert_eq!(get(&st, "bvh_quality"), "low"); // untouched!

        apply_preset(&mut st, GraphicsPreset::PrettyLow);
        assert_eq!(get(&st, "draw_scale"), "10%");
        assert_eq!(get(&st, "texture_detail"), "1 level down");
        assert_eq!(get(&st, "global_illumination_quality"), "medium");
        assert_eq!(get(&st, "manual_mip_bias"), "-1");
        assert_eq!(get(&st, "max_tex_upgrades_per_frame"), "20");
        assert_eq!(get(&st, "vehicle_max_texture_quality"), "high");

        apply_preset(&mut st, GraphicsPreset::SandyPascalPc);
        assert_eq!(get(&st, "shadow_rendering"), "near");
        assert_eq!(get(&st, "draw_scale"), "30%");
        assert_eq!(get(&st, "texture_detail"), "1 level down");
        assert_eq!(get(&st, "global_illumination_quality"), "medium");
        assert_eq!(get(&st, "max_tex_upgrades_per_frame"), "20");
        assert_eq!(get(&st, "directional_shadow_quality"), "medium");

        apply_preset(&mut st, GraphicsPreset::Ultra);
        assert_eq!(get(&st, "shadow_rendering"), "all");
        assert_eq!(get(&st, "directional_shadow_quality"), "ultra");
        assert_eq!(get(&st, "lighting_quality"), "ultra");
        assert_eq!(get(&st, "global_illumination_quality"), "high");
        assert_eq!(get(&st, "volumetrics_quality"), "high");
        assert_eq!(get(&st, "draw_scale"), "100%");
        assert_eq!(get(&st, "water_reflection_res_x"), "1024");
        assert_eq!(get(&st, "water_reflection_res_y"), "512");
        assert_eq!(get(&st, "max_tex_upgrades_per_frame"), "20");
        assert_eq!(get(&st, "bvh_quality"), "low"); // still untouched!

        assert!(st.opts.iter().all(|o| o.queued.is_none() && o.running.is_none()));
        assert!(!st.menu.staged.is_empty());
        assert!(st.menu.staged.len() <= PRESET_KEYS.len());
        apply_preset(&mut st, GraphicsPreset::Custom);
        assert_eq!(get(&st, "shadow_rendering"), "all");
        assert_eq!(get(&st, "draw_scale"), "20%");
        assert_eq!(get(&st, "crowd_density"), "40%");
        assert_eq!(get(&st, "small_cull_threshold"), "12");
        assert_eq!(get(&st, "water_reflection_ssr"), "on");
        assert_eq!(get(&st, "upscaler_mode"), "balanced");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bilingual_locale_selection_and_labels() {
        assert!(!lang_is_english(None, 0x0419)); // Russian Windows -> RU
        assert!(lang_is_english(None, 0x0409)); // US English Windows -> EN
        assert!(lang_is_english(None, 0x0407)); // German Windows -> EN
        assert!(lang_is_english(Some("en"), 0x0419)); // explicit LARP_LANG=en
        assert!(!lang_is_english(Some("ru"), 0x0409)); // explicit LARP_LANG=ru
        assert_eq!(tab_names(true), ["Graphics", "Advanced", "Controls"]);
        assert_eq!(tab_names(false), ["Графика", "Дополнительно", "Управление"]);
        assert_eq!(GraphicsPreset::Custom.pill_label(true), "Custom");
        assert_eq!(GraphicsPreset::Custom.pill_label(false), "Свои настройки");
        assert_eq!(value_text("balanced", true), "Balanced");
        assert_eq!(value_text("balanced", false), "Баланс");
    }
}
