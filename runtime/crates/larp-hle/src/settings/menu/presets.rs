//! SandyPascal Studio live graphics presets for F10.
//!
//! Applies safe live detail, shadows, water and texture streaming settings
//! together without touching dangerous AliasPool-recreating RT/BVH fields.

use std::path::Path;

use crate::settings::{Opt, QUEUED, State, ours, save_choice};
use larp_game::settings::When;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum GraphicsPreset {
    UltraLow,
    VeryLow,
    Low,
    Medium,
    High,
    Ultra,
    PrettyLow,
    SandyPascalPc,
    SandyPascalBoost,
    #[default]
    Custom,
}

impl GraphicsPreset {
    pub(super) fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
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

    pub(super) fn label(id: &str) -> &'static str {
        let ru = larp_overlay::is_ru();
        match Self::from_id(id).unwrap_or(Self::Custom) {
            Self::UltraLow => if ru { "Макс. FPS" } else { "Max FPS" },
            Self::VeryLow => if ru { "Оч. низкий" } else { "Very Low" },
            Self::Low => if ru { "Низкий" } else { "Low" },
            Self::Medium => if ru { "Средний" } else { "Medium" },
            Self::High => if ru { "Высокий" } else { "High" },
            Self::Ultra => if ru { "Ультра" } else { "Ultra" },
            Self::PrettyLow => if ru { "Красивый Low" } else { "Pretty Low" },
            Self::SandyPascalPc => if ru { "Сбаланс. (8 ГБ)" } else { "Balanced (8 GB)" },
            Self::SandyPascalBoost => if ru { "Буст FPS" } else { "Boost FPS" },
            Self::Custom => if ru { "Свои настройки" } else { "Custom" },
        }
    }
}

/// Safe live keys managed by SandyPascal presets.
pub(super) const PRESET_KEYS: &[&str] = &[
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

pub(super) fn is_preset_key(key: &str) -> bool {
    PRESET_KEYS.contains(&key)
}

fn preset_value(preset: GraphicsPreset, key: &str) -> &'static str {
    use GraphicsPreset::*;
    match key {
        "texture_detail" => match preset {
            UltraLow | VeryLow => "2 levels down",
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
        "crowd_density" | "traffic_density" => match preset {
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
        "global_illumination_quality" | "shadow_soft_shadows" | "volumetrics_quality" => match preset {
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
        | "water_surface_wave_sim_quality"
        | "water_tessellation_quality"
        | "tree_quality"
        | "decal_quality"
        | "imposter_quality"
        | "pom_quality"
        | "subsurface_scatter_quality"
        | "alpha_transmission"
        | "timecycle_quality" => match preset {
            UltraLow | VeryLow | Low | SandyPascalBoost => "low",
            PrettyLow | SandyPascalPc | Medium => "medium",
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
            // Keep >= 0.25 so tree trunks and close sub-meshes never vanish.
            UltraLow | VeryLow | PrettyLow | SandyPascalBoost | Low => "0.25",
            SandyPascalPc | Medium => "0.5",
            High => "0.75",
            Ultra => "1",
            Custom => "default",
        },
        "small_cull_threshold" => match preset {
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

fn custom_path(settings_path: &Path) -> std::path::PathBuf {
    settings_path.with_file_name("settings-custom.ini")
}

pub(super) fn save_custom_snapshot(settings_path: &Path, opts: &[Opt]) {
    let mut out = String::from(
        "; SandyPascal: saved Custom profile.\n\
         ; Never overwritten when switching to built-in presets.\n",
    );
    for opt in opts {
        if !is_preset_key(opt.def.key) {
            continue;
        }
        let val = opt.wanted.map_or("default", |i| opt.def.choices[i].text);
        out.push_str(&format!("{} = {}\n", opt.def.key, val));
    }
    let path = custom_path(settings_path);
    let tmp = path.with_extension("ini.new");
    if std::fs::write(&tmp, out).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn load_custom_map(settings_path: &Path) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    if let Ok(text) = std::fs::read_to_string(custom_path(settings_path)) {
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with([';', '#', '[']) {
                continue;
            }
            if let Some((k, v)) = t.split_once('=') {
                map.insert(k.trim().to_owned(), v.trim().to_owned());
            }
        }
    }
    map
}

/// Applies `preset_id` to all managed live graphics options and persists `settings.ini`.
pub(super) fn apply(s: &mut State, preset_id: &str) {
    let Some(preset) = GraphicsPreset::from_id(preset_id) else {
        return;
    };
    let custom_values = if preset == GraphicsPreset::Custom {
        load_custom_map(&s.path)
    } else {
        std::collections::HashMap::new()
    };
    let mut any_queued = false;
    for opt in &mut s.opts {
        if !is_preset_key(opt.def.key) || opt.env.is_some() || opt.held().is_some() {
            continue;
        }
        let val_str = if preset == GraphicsPreset::Custom {
            custom_values
                .get(opt.def.key)
                .map(String::as_str)
                .unwrap_or("default")
        } else {
            preset_value(preset, opt.def.key)
        };
        let pick = if opt.def.is_default_value(val_str) {
            None
        } else {
            match opt.def.choice_index(val_str) {
                Some(idx) => Some(idx),
                None => continue,
            }
        };
        if opt.wanted == pick {
            continue;
        }
        let text = pick.map_or("default", |i| opt.def.choices[i].text);
        if save_choice(&s.path, &mut s.file, opt.def, text).is_err() {
            continue;
        }
        opt.wanted = pick;
        match opt.when(s.live) {
            When::Now | When::Reset if !opt.def.target.in_block() => {
                opt.running = pick;
                ours(opt.def, pick.map(|i| opt.def.choices[i].value));
            }
            When::Now | When::Reset => {
                opt.queued = Some(pick);
                any_queued = true;
            }
            When::Start(_) => {}
        }
    }
    if any_queued {
        QUEUED.store(true, std::sync::atomic::Ordering::Release);
    }
    let _ = std::fs::write(s.path.with_file_name("settings-preset.txt"), preset_id);
    larp_gpu::settings_applied();
}
