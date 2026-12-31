//! SandyPascal Studio live graphics presets for F10.
//!
//! Applies safe live detail, shadows, water and texture streaming settings
//! together without touching dangerous AliasPool-recreating RT/BVH fields.

use std::path::Path;

use crate::settings::{Opt, QUEUED, State, ours, read_ini, save_ini, file};
use larp_game::settings::When;

#[path="values.rs"]
mod values;
pub(in crate::settings) use values::{GraphicsPreset, is_preset_key};
use values::preset_value;

impl GraphicsPreset {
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
pub(super) fn apply(s: &mut State, preset_id: &str) -> std::io::Result<()> {
    let Some(preset) = GraphicsPreset::from_id(preset_id) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let custom_values = if preset == GraphicsPreset::Custom {
        load_custom_map(&s.path)
    } else {
        std::collections::HashMap::new()
    };
    let previous = read_ini(&s.path)?;
    let mut pending = file::File::parse(&previous.clone().unwrap_or_else(|| s.file.text()));
    let mut changes = Vec::new();
    for (idx, opt) in s.opts.iter().enumerate() {
        if opt.def.key == "graphics_preset" {
            pending.set(opt.def.key, preset_id, opt.def.page);
            changes.push((idx, opt.def.choice_index(preset_id)));
            continue;
        }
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
        pending.set(opt.def.key, text, opt.def.page);
        changes.push((idx, pick));
    }
    save_ini(&s.path, previous.as_deref(), &pending.text())?;
    s.file = pending;
    let mut any_queued = false;
    for (idx, pick) in changes {
        let opt = &mut s.opts[idx];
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
    Ok(())
}
