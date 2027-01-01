//! The rows in F10. The game definitions own the values and how they apply.
use std::borrow::Cow;

use larp_game::settings::Setting;
use crate::settings::definitions;

use crate::modules::gameinput::mnk;

use super::controls::Id;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    Graphics,
    Display,
    Controls,
    KeyBindings,
    Mods,
    Advanced,
}

impl Tab {
    pub(super) const ALL: [Tab; 6] = [
        Self::Graphics,
        Self::Display,
        Self::Controls,
        Self::KeyBindings,
        Self::Mods,
        Self::Advanced,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Graphics => larp_overlay::tr("Graphics", "Графика"),
            Self::Display => larp_overlay::tr("Display", "Экран"),
            Self::Controls => larp_overlay::tr("Controls", "Управление"),
            Self::KeyBindings => larp_overlay::tr("Key bindings", "Клавиши"),
            Self::Mods => larp_overlay::tr("Mods", "Моды"),
            Self::Advanced => larp_overlay::tr("Advanced", "Дополнительно"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Item {
    Option(&'static str),
    Control(Id),
}

pub(super) struct Group {
    pub title: &'static str,
    pub note: Option<&'static str>,
    pub major: bool,
    pub items: &'static [Item],
}

const fn group(title: &'static str, items: &'static [Item]) -> Group {
    Group { title, items, note: None, major: false }
}

pub(super) fn groups(tab: Tab) -> &'static [Group] {
    match tab {
        Tab::Graphics => &[PRESET, IMAGE, SMOOTHNESS, DETAIL, EFFECTS, EXPERIMENTAL],
        Tab::Display => &[SCREEN, BRIGHTNESS, CAMERA, OVERLAYS],
        Tab::Controls => CONTROLS,
        Tab::KeyBindings => BINDINGS,
        Tab::Mods => &[MODS_PLUGINS, MODS_WEATHER],
        Tab::Advanced => &[RENDERING, OVERRIDES, SHADOWS, LIGHTING, WATER, TEXTURES, WORLD],
    }
}

pub(super) fn group_title(title: &'static str) -> &'static str {
    if !larp_overlay::is_ru() {
        return title;
    }
    match title {
        "SandyPascal Preset" => "Пресет SandyPascal",
        "Image quality" => "Качество изображения",
        "Smoothness and response" => "Плавность и отклик",
        "Detail" => "Детализация",
        "Effects" => "Эффекты",
        "Experimental" => "Экспериментальные",
        "Screen" => "Экран",
        "Brightness and HDR" => "Яркость и HDR",
        "Camera" => "Камера",
        "Overlays" => "Оверлеи",
        "Mouse" => "Мышь",
        "Keyboard" => "Клавиатура",
        "Driving" => "Вождение",
        "Aircraft" => "Самолёты",
        "Controller" => "Геймпад",
        "On foot" => "Пешком",
        "Combat" => "Бой",
        "Vehicles" => "Транспорт",
        "Phone and menus" => "Телефон и меню",
        "Minigames" => "Мини-игры",
        "Defaults" => "Сброс",
        "Rendering" => "Рендеринг",
        "Engine overrides" => "Параметры движка",
        "Shadows" => "Тени",
        "Lighting" => "Освещение",
        "Water" => "Вода",
        "Textures" => "Текстуры",
        "World" => "Мир",
        "Weather and atmosphere" => "Погода и атмосфера",
        "Installed plugins" => "Установленные плагины (runtime/mods)",
        _ => title,
    }
}

const OVERRIDES: Group = Group {
    title: "Engine overrides",
    note: Some("Console settings that were never tested on PC. Some do nothing, and some can break the picture."),
    major: true,
    items: &[],
};

const MODS_PLUGINS: Group = Group {
    title: "Installed plugins",
    note: Some("Drop .dll or .asi plugins into runtime/mods/. ViceHook.dll and SandyTelemetry.asi are bundled."),
    major: true,
    items: &[],
};

const CONTROLS: &[Group] = &[
    group("Mouse", &[
        Item::Control(Id::AimSensitivity),
        Item::Control(Id::StickSensitivity),
        Item::Control(Id::InvertY),
        Item::Control(Id::WheelWeaponSwitch),
    ]),
    group("Keyboard", &[
        Item::Control(Id::SprintMode),
        Item::Control(Id::NativeActions),
        Item::Control(Id::AutoPadLayout),
        Item::Control(Id::PromptStyle),
    ]),
    group("Driving", &[Item::Control(Id::KeyboardDriving), Item::Control(Id::VehicleAutoCenter)]),
    CONTROLLER,
];

// Resolve names at compile time so rearranging mnk::CONTROLS cannot move a binding to the wrong group.
const fn bind(key: &str) -> Item {
    let mut i = 0;
    while i < mnk::CONTROLS.len() {
        let candidate = mnk::CONTROLS[i].key.as_bytes();
        if candidate.len() == key.len() {
            let mut j = 0;
            while j < key.len() && candidate[j] == key.as_bytes()[j] {
                j += 1;
            }
            if j == key.len() {
                return Item::Control(Id::Bind(i));
            }
        }
        i += 1;
    }
    panic!("unknown binding")
}

const BINDINGS: &[Group] = &[
    group("On foot", &[
        bind("MoveUp"), bind("MoveDown"), bind("MoveLeft"), bind("MoveRight"),
        bind("A"), bind("X"), bind("LS"), bind("RS"), bind("CameraNext"), bind("LeftStickMouse"), bind("Dive"), bind("Sprint"),
    ]),
    group("Combat", &[
        bind("RT"), bind("LT"), bind("B"), bind("LB"), bind("RB"),
        bind("QuickThrow"), bind("SwitchShoulder"), bind("Focus"),
    ]),
    group("Vehicles", &[
        bind("Y"), bind("Handbrake"), bind("VehicleRadio"), bind("Horn"), bind("Headlights"), bind("VehicleAim"),
    ]),
    group("Aircraft", &[
        bind("AircraftYawLeft"), bind("AircraftYawRight"), bind("AircraftPitchForward"),
        bind("AircraftPitchBack"), bind("AircraftGear"), bind("AircraftRollLeft"),
        bind("AircraftRollRight"),
    ]),
    group("Phone and menus", &[
        bind("DpadRight"), bind("DpadUp"), bind("View"), bind("Menu"), bind("DpadDown"), bind("DpadLeft"),
    ]),
    group("Minigames", &[
        bind("RightStickMouse"), bind("LookUp"), bind("LookDown"), bind("LookLeft"), bind("LookRight"),
    ]),
    group("Defaults", &[Item::Control(Id::ResetDefaults)]),
];

pub(super) struct Words {
    pub label: &'static str,
    pub about: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind { Stepper, Switch, Slider, Fixed }

struct Entry {
    words: Words,
    kind: Kind,
    visible: fn(&dyn Fn(&str) -> f64) -> bool,
    descending: bool,
}

const fn row(label: &'static str, about: &'static str) -> Entry {
    Entry { words: Words { label, about }, kind: Kind::Stepper, visible: |_| true, descending: false }
}

impl Entry {
    const fn when(mut self, visible: fn(&dyn Fn(&str) -> f64) -> bool) -> Self {
        self.visible = visible;
        self
    }

    const fn slider(mut self) -> Self {
        self.kind = Kind::Slider;
        self
    }

    const fn reverse(mut self) -> Self {
        self.descending = true;
        self
    }
}

// Keep each key in one place, both for the ordered group and for lookup by key.
macro_rules! options {
    ($($group:ident($title:literal) { $($key:literal => $row:expr,)+ })+) => {
        $(const $group: Group = group($title, &[$(Item::Option($key)),+]);)+

        fn entry(key: &str) -> Option<Entry> {
            match key {
                $($($key => Some(const { $row }),)+)+
                _ => None,
            }
        }
    };
}

options! {
    PRESET("SandyPascal Preset") {
        "graphics_preset" => row("Graphics preset",
            "Quick live graphics profiles from SandyPascal Studio. Switches safe detail, shadows, water and streaming settings at once."),
    }
    IMAGE("Image quality") {
        "upscaler" => row("Upscaling",
            "Rebuilds a sharp image from fewer pixels. TAAU is the game's own upscaler. DLSS needs an RTX GPU."),
        "upscaler_mode" => row("Upscaling mode",
            "Lower modes render fewer pixels for more FPS. Native renders at full resolution.")
            .when(|v| v("upscaler") > 0.0),
        "upscaler_sharpening" => row("Sharpness",
            "Raise it for crisper detail. Too high adds bright halos around edges.")
            .slider().when(|v| v("upscaler") > 0.0),
        "upscaler_sharpener" => row("Sharpening filter",
            "RCAS and NIS work with DLSS and FSR. CAS needs DLSS.")
            .when(|v| v("upscaler") > 0.0 && v("upscaler_sharpening") > 0.0),
        "ray_reconstruction" => row("Ray Reconstruction",
            "Uses DLSS to clean up noise in ray-traced reflections and shadows. Uses more VRAM."),
        "raw_reflections" => row("Raw reflections",
            "Sharper, fuller reflections, especially on water. Costs some FPS. If they fail, most of that stays until a restart. Needs DLSS with Ray Reconstruction, and both stay on while raw reflections run.")
            .when(|v| v("upscaler") == 1.0 && v("ray_reconstruction") > 0.0),
    }
    SMOOTHNESS("Smoothness and response") {
        "frame_generation" => row("Frame generation",
            "Adds frames for smoother motion. Needs DLSS, FSR or XeSS upscaling. It adds input delay, so turn it on \
             when the game already runs at 40 FPS or more."),
        "frame_generator" => row("Frame generation type",
            "MVFG (SandyPascal) works on any GPU up to 4x. DLSS needs an RTX GPU. FSR gives 2x on any card.")
            .when(|v| v("frame_generation") > 0.0),
        "reflex" => row("NVIDIA Reflex",
            "Makes the game react faster to your input. Boost also keeps the GPU clock high, which uses more power."),
        "frame_warp" => row("Reflex Frame Warp",
            "Experimental. Shifts each frame to your latest aim. Needs an RTX GPU and an upscaler. Works with DLSS \
             frame generation or with frame generation off."),
        "frame_pacing" => row("Smooth frame pacing",
            "Keeps frames evenly spaced when the game runs below the frame rate limit. May add a little input delay."),
    }
    DETAIL("Detail") {
        "sun_shadow_tile_cap" => row("Sun shadow tile limit", "Cap the size of sun shadow tiles. Stock keeps the original limit."),
        "mirror_render_scale_cap" => row("Mirror scale limit", "Limit the resolution used for mirrors."),
        "shadow_rendering" => row("Shadow cascades",
            "Controls sun shadow cascades live: All (full), Near (2), Close (1), or Off for maximum FPS."),
        "texture_detail" => row("Texture quality",
            "Lower this first if you run out of VRAM. Each step down halves the resolution of streamed textures.")
            .reverse(),
        "texture_sharpness" => row("Texture sharpness",
            "Sharp keeps fine texture detail when upscaling. Choose Soft if metal grating or fabric shimmers. Applies \
             after a restart.")
            .reverse(),
        "anisotropic_filtering" => row("16x anisotropic filtering",
            "Keeps roads, floors and walls sharp when seen at a low angle. Off uses the game's own, lower levels. Applies \
             after a restart, which prepares some shaders again."),
        "full_reflections" => row("Full-detail reflections",
            "Reflections in water and glass look sharper. Costs some FPS. Applies after a restart."),
        "draw_scale" => row("Draw distance",
            "How far away objects and grass keep their detail. Below 100%, the game also hides more small objects.")
            .slider(),
        "crowd_density" => row("Pedestrian density", "Fewer pedestrians take load off the CPU in busy areas.").slider(),
        "traffic_density" => row("Traffic density",
            "Fewer moving and parked vehicles take load off the CPU in busy areas.").slider(),
    }
    EFFECTS("Effects") {
        "motion_blur" => row("Motion blur", "Blurs fast movement."),
        "depth_of_field" => row("Depth of field", "Blurs whatever is outside the camera's focus, mostly in cutscenes."),
        "color_filter" => row("Colour filter",
            "Reduces the yellow cast in the picture. 0% leaves it unchanged; 100% gives the strongest correction.").slider(),
        "vignette" => row("Vignette", "Darkens the corners of the screen."),
        "aim_vignette" => row("Aim and speed vignette", "Darkens the corners while you aim or drive fast."),
        "dark_edges" => row("Dark screen edges",
            "Darkens the borders of the picture. If the edges look blocky with this off, turn it back on."),
        "heat_haze" => row("Heat haze", "Shimmer above hot roads and engines."),
    }
    MODS_WEATHER("Weather and atmosphere") {
        "snow_mode" => row("Snow (Leonida)",
            "Turns on the game's unused snow renderer across Vice City and converts rain to falling snow (VI-Snow, MIT, 1.0.2.1)."),
        "rain_fix" => row("Rain fix",
            "Restores missing rain in free roam with smooth onset gating (waits until 30% transition so clear skies stay dry)."),
        "weather_override" => row("Weather override",
            "Live free-roam weather using real 1.0.2.1 types (missions keep their own weather). Pair Rain or Drizzle with Snow for snowfall."),
    }
    EXPERIMENTAL("Experimental") {
        "neural_rendering" => row("Neural Rendering",
            "DLSS 5 lighting for RTX GPUs. Needs Windows and an upscaler. Uses a lot of GPU power and VRAM. \
             Not for GTX cards."),
        "neural_rendering_scale" => row("Neural Rendering resolution",
            "Lower values reduce GPU work and soften fine detail. Your display resolution stays the same.")
            .slider().when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_passes" => row("Neural Rendering passes",
            "Extra passes cost GPU time and VRAM. Cards with 8 GB or low available memory run at 1x even when you choose 2x or 3x.")
            .when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_style" => row("Neural Rendering style",
            "Natural keeps the game's exposure and colours. Standard and cinematic add stronger contrast and shadow darkening.")
            .when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_strength" => row("Neural Rendering strength",
            "Blends the neural picture with the game's own picture in linear light. Lower values keep more of the original lighting.")
            .slider().when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_detail" => row("Neural Rendering detail",
            "Fine surface detail and micro-contrast added by DLSS 5. Lower values reduce sharpening without lowering resolution.")
            .slider().when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_local_tone" => row("Neural Rendering local tone",
            "Local contrast and tone mapping strength applied by DLSS 5 (default 0%). Updates live without recreating the model.")
            .slider().when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_skin_detail" => row("Neural Rendering skin detail",
            "Detail strength on character skin: Auto follows the model default, or set 0% to 100% live without recreating the model.")
            .when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_auto_mask" => row("Neural Rendering auto mask",
            "Lets DLSS 5 automatically mask characters and foreground elements (default on). Updates live.")
            .when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_preset" => row("Neural Rendering preset",
            "Model variant: Auto lets the driver choose, A is the main model, and B is the lighter, faster model.")
            .when(|v| v("neural_rendering") > 0.0),
    }
    SCREEN("Screen") {
        "display_mode" => row("Display mode", "Alt+Enter switches between them while you play."),
        "resolution" => row("Resolution",
            "The game sets this once when it starts. Change it in the launcher before you play."),
        "frame_rate" => row("Frame rate limit",
            "A steady lower limit can feel smoother than a higher frame rate that jumps around."),
    }
    BRIGHTNESS("Brightness and HDR") {
        "gamma" => row("Gamma", "Higher values look darker.").slider().when(|v| v("hdr") == 0.0),
        "hdr" => row("HDR", "Turn on HDR in the Windows display settings first."),
        "hdr_peak_brightness" => row("Peak brightness",
            "Set this to your display's maximum brightness. Too high can turn highlights plain white.")
            .slider().when(|v| v("hdr") > 0.0),
        "hdr_brightness" => row("Picture brightness", "Overall brightness in HDR.").slider().when(|v| v("hdr") > 0.0),
        "hdr_black_level" => row("Black level", "Lower it for deeper blacks. Raise it if dark areas lose detail.")
            .slider().when(|v| v("hdr") > 0.0),
        "hdr_paper_white" => row("HUD brightness", "Brightness of the HUD, the menus and these overlays.")
            .slider().when(|v| v("hdr") > 0.0),
        // PascalVODKA's two live picture rows.
        "exposure" => row("Exposure",
            "Brightens or darkens the finished picture, in EV steps from -2 to +2. Applies at once."),
        "lighting_preset" => row("Lighting preset",
            "GTX 10 light stand-in. File follows ambient-live.txt, Day / indoor lifts dark rooms, Night / contrast \
             keeps outdoor nights deep. Applies at once."),
    }
    CAMERA("Camera") {
        "first_person" => row("First-person view",
            "Shows your character's view on foot and in vehicles. \
             Requires game version 1.0.2.1."),
        "first_person_fov" => row("First-person field of view",
            "How wide the view is, measured horizontally at 16:9. Zoom still works.")
            .slider().when(|v| v("first_person") > 0.0),
    }
    OVERLAYS("Overlays") {
        "menu_key" => row("Settings menu key", "Open or close settings. Reset to restore F10."),
        "first_person_key" => row("First-person key", "Choose Off to free F7 for another action."),
        "perf_overlay" => row("Performance overlay",
            "Show a compact frame rate display or detailed performance statistics."),
        "panel_scale" => row("Performance overlay size",
            "Size of the performance overlay. Large sizes shrink to fit your screen.").slider(),
        "panel_key" => row("Performance overlay key",
            "Cycle the performance overlay between Off, Simple and Full. Choose Off to disable the shortcut."),
        "panel_position" => row("Performance overlay position",
            "Choose which corner of the screen shows the performance overlay."),
        "menu_scale" => row("Settings menu size",
            "Resize the settings menu and its text. The menu stays centered.").slider(),
        "overlay_opacity" => row("Overlay opacity",
            "Lower values show more of the game behind the performance overlay, settings and notices. Text stays solid.").slider(),
        "perf_alerts" => row("Performance alerts",
            "Auto warns you when VRAM, memory or shader compilation lowers your FPS. \
             Always shows what is holding your FPS back at the top of the screen."),
    }
    CONTROLLER("Controller") {
        "left_stick_sensitivity" => row("Left stick sensitivity",
            "Below 100% also reduces movement speed and steering at full tilt.").slider(),
        "left_stick_curve" => row("Left stick response", "Quadratic gives finer control near the center of the stick."),
        "right_stick_sensitivity" => row("Right stick sensitivity",
            "Below 100% also lowers the top turn speed.").slider(),
        "right_stick_curve" => row("Right stick response",
            "Quadratic gives finer control near the center of the stick."),
    }
    RENDERING("Rendering") {
        "scaling_mode" => row("Render scale", "Render resolution when upscaling is TAAU.")
            .slider().when(|v| v("upscaler") == 0.0),
        "taa" => row("Temporal anti-aliasing",
            "Smooths jagged edges by blending several frames. Set to 0 to turn it off."),
        "motion_blur_limit" => row("Motion blur limit", "The longest streak the blur can make.")
            .when(|v| v("motion_blur") > 0.0),
        "motion_blur_scale" => row("Motion blur strength", "How strong the blur is.")
            .when(|v| v("motion_blur") > 0.0),
        "frame_warp_reach" => row("Frame Warp reach",
            "The most Frame Warp can turn the view in one frame. Above 1.9° the screen edges can blur.")
            .when(|v| v("frame_warp") > 0.0),
        "sync_interval" => row("Sync interval",
            "How many display refreshes each frame lasts. Only sets the frame rate when the game's limit is zero."),
    }
    SHADOWS("Shadows and ray tracing") {
        "directional_shadow_quality" => row("Sun shadows", "Quality of the sun's shadows."),
        "local_shadow_quality" => row("Local light shadows", "Quality of shadows cast by nearby lights."),
        "rt_directional_shadows" => row("Ray-traced sun shadows", "Quality of ray-traced shadows cast by the sun."),
        "rt_local_shadows" => row("Ray-traced local shadows", "Quality of ray-traced shadows cast by nearby lights."),
        "rt_lod_light_shadows" => row("Ray-traced distant lights",
            "Uses ray tracing for shadows cast by distant lights."),
        "rt_dynamic_shadows" => row("Ray-traced moving shadows", "Uses ray tracing for shadows of moving objects."),
        "bvh_quality" => row("Ray-tracing detail",
            "Quality of the structures the game uses to trace rays through the scene."),
        "directional_screen_space_shadow_quality" => row("On-screen sun shadows",
            "Quality of sun shadows calculated from what is visible on screen."),
        "world_height_shadow_quality" => row("Terrain shadows",
            "Quality of shadows calculated from the height of the terrain."),
        "shadow_alpha_shadow_quality" => row("See-through shadows", "Quality of shadows cast by see-through surfaces."),
        "shadow_alpha_tinted_shadows" => row("Tinted shadows", "Lets see-through surfaces tint their shadows."),
        "shadow_grass_shadows" => row("Grass shadows", "Quality of shadows cast by grass."),
        "shadow_long_shadows" => row("Long shadows", "Lets objects cast long shadows."),
        "shadow_particle_shadows" => row("Particle shadows", "Lets particles cast shadows."),
        "shadow_soft_shadows" => row("Soft shadows", "Quality of the soft edges of shadows."),
    }
    LIGHTING("Lighting and fog") {
        "global_illumination_quality" => row("Global illumination", "Quality of light that bounces off surfaces."),
        "volumetrics_quality" => row("Fog and light shafts", "Quality of effects such as fog and shafts of light."),
        "lighting_quality" => row("Lighting", "Quality of the lighting in the scene."),
        "volumetrics_lighting_quality" => row("Fog lighting",
            "Quality of the lighting in fog and other effects in the air."),
        "volumetrics_raymarch_resolution_unclamped" => row("Uncapped fog resolution",
            "Removes the resolution limit when tracing light through fog and similar effects."),
        "alpha_transmission" => row("Light through thin surfaces",
            "Quality of light passing through leaves, cloth and other thin surfaces."),
        "subsurface_scatter_quality" => row("Light under the skin",
            "Quality of light scattered just below surfaces such as skin."),
        "lens_flares_screen_res_div_exponent" => row("Lens flare resolution",
            "Resolution of lens flares as a fraction of the screen size.").reverse(),
        "timecycle_quality" => row("Time of day",
            "Quality of lighting and other effects that change with the time of day."),
    }
    WATER("Water and reflections") {
        "water_quality" => row("Water", "Quality of the water in the scene."),
        "reflection_quality" => row("Reflections", "Quality of reflections."),
        "mirror_quality" => row("Mirrors", "Quality of reflections in mirrors."),
        "water_lighting_quality" => row("Water lighting", "Quality of the lighting on water."),
        "water_reflection_res_x" => row("Water reflection width", "Width of the reflection on water, in pixels."),
        "water_reflection_res_y" => row("Water reflection height", "Height of the reflection on water, in pixels."),
        "water_reflection_ssr" => row("On-screen reflections on water",
            "Uses what is visible on screen to draw reflections on water."),
        "water_simulation_quality" => row("Water movement", "Quality of the water simulation."),
        "water_surface_wave_sim_quality" => row("Surface waves", "Quality of waves on the surface of the water."),
        "water_tessellation_quality" => row("Water surface detail",
            "How finely the game divides the water surface into shapes."),
        "ssro_sample_count" => row("Reflection and shading samples",
            "How many samples the game takes from the screen for reflections and shading where light is blocked."),
    }
    TEXTURES("Textures and distance") {
        "grass_lod" => row("Grass distance", "How far away grass keeps its detail.").slider(),
        "lod_scale" => row("Object distance", "How far away objects keep their detail.").slider(),
        "tex_lod_scale_global" => row("Texture distance", "How far away textures keep their detail.").slider(),
        "tex_lod_scale_mat_high" => row("High-detail material distance",
            "How far away textures on high-detail materials keep their detail.").slider(),
        "tex_lod_scale_mat_med" => row("Medium-detail material distance",
            "How far away textures on medium-detail materials keep their detail.").slider(),
        "tex_lod_scale_mat_low" => row("Low-detail material distance",
            "How far away textures on low-detail materials keep their detail.").slider(),
        "tex_lod_scale_buildings" => row("Building texture distance",
            "How far away building textures keep their detail.").slider(),
        "tex_lod_scale_objects" => row("Object texture distance",
            "How far away object textures keep their detail.").slider(),
        "tex_lod_scale_hd" => row("Detailed model texture distance",
            "How far away textures on high-detail models keep their detail.").slider(),
        "tex_lod_scale_orphan_hd" => row("Standalone model texture distance",
            "How far away textures keep their detail on high-detail models without a parent model.").slider(),
        "tex_lod_scale_lod" => row("Distant model textures",
            "How far away textures on distant models keep their detail.").slider(),
        "tex_lod_scale_slod1" => row("Far model textures, level 1",
            "How far away textures keep their detail on the first level of far models.").slider(),
        "tex_lod_scale_slod2" => row("Far model textures, level 2",
            "How far away textures keep their detail on the second level of far models.").slider(),
        "tex_lod_scale_slod3" => row("Far model textures, level 3",
            "How far away textures keep their detail on the third level of far models.").slider(),
        "tex_lod_scale_slod4" => row("Far model textures, level 4",
            "How far away textures keep their detail on the fourth level of far models.").slider(),
        "texture_quality" => row("Engine texture quality",
            "No part of the game is known to read this texture quality setting."),
        "texture_streaming_quality" => row("Texture streaming",
            "Quality of texture loading as you move through the world."),
        "max_tex_upgrades_per_frame" => row("Texture upgrades per frame",
            "How many textures can switch to a higher level of detail in one frame."),
        "manual_mip_bias" => row("Texture detail bias",
            "Negative values sharpen textures and positive values soften them.").reverse(),
        "decoration_resolution_shift" => row("Decoration texture resolution",
            "Resolution of decoration textures as a fraction of their full size.").reverse(),
        "small_cull_threshold" => row("Small object cutoff",
            "Objects smaller than this are hidden, so lower values keep more objects visible.").reverse(),
        "imposter_quality" => row("Distant stand-ins", "Quality of the flat images that stand in for distant objects."),
        "sharpen_intensity" => row("Engine sharpening",
            "No part of the game is known to read this extra sharpening strength.").slider(),
    }
    WORLD("World, vehicles and people") {
        "particle_quality" => row("Particles", "Quality of particles such as smoke, sparks and dust."),
        "tree_quality" => row("Trees", "Quality of the trees in the scene."),
        "vehicle_hd_count" => row("High-detail vehicles",
            "How many vehicles can appear in high detail at once.").slider(),
        "vehicle_lod_bias" => row("Vehicle detail bias", "Adjusts the level of detail the game chooses for vehicles."),
        "vehicle_max_texture_quality" => row("Vehicle texture limit", "Highest texture quality allowed for vehicles."),
        "damage_models_enabled" => row("Damage models", "Shows damage to vehicles and objects."),
        "ped_max_texture_quality" => row("Character texture limit", "Highest texture quality allowed for people."),
        "ped_prop_max_texture_quality" => row("Accessory texture limit",
            "Highest texture quality allowed for people's accessories."),
        "weapon_max_texture_quality" => row("Weapon texture limit", "Highest texture quality allowed for weapons."),
        "hair_gpu_memory_budget" => row("Hair memory budget", "How much GPU memory the game sets aside for hair."),
        "hair_simulation_quality" => row("Hair movement", "Quality of the hair simulation."),
        "fur_display_quality" => row("Fur", "Quality of the fur the game draws."),
        "tree_tessellation_enabled" => row("Extra tree geometry",
            "Divides tree surfaces into smaller shapes for finer detail."),
        "tessellation" => row("Surface detail", "How finely the game divides surfaces into smaller shapes."),
        "pom_quality" => row("Surface depth", "Quality of the depth effect that makes flat textures look uneven."),
        "decal_quality" => row("Decals", "Quality of markings applied to surfaces."),
        "deepsurface_quality" => row("Snow, mud and sand",
            "Quality of surfaces that change shape, such as snow, mud and sand."),
        "map_msaa" => row("Smooth map edges", "Uses multiple samples per pixel to smooth edges on the map."),
        "vrs_enabled" => row("Variable-rate shading",
            "Lets the GPU shade different parts of the picture at different levels of detail."),
        "async_compute_enabled" => row("Asynchronous compute",
            "Lets the game send calculations to a separate GPU queue."),
        "transfer_queues_enabled" => row("Transfer queues", "Lets the game use separate queues for data transfers."),
        "desired_fps" => row("Desired frame rate",
            "No part of the game is known to read this second frame rate setting."),
        "graphics_quality_preset" => row("Engine graphics preset",
            "No part of the game is known to read this graphics preset number."),
    }
}

pub(super) fn words(key: &str) -> Words {
    let base = if let Some(e) = entry(key) {
        e.words
    } else {
        match definitions().find(|s| s.key == key) {
            Some(s) => Words { label: s.label, about: s.about },
            None => Words { label: "", about: "" },
        }
    };
    if !larp_overlay::is_ru() {
        return base;
    }
    let (label, about) = match key {
        "graphics_preset" => ("Пресет графики", "Применяет набор настроек. Ручное изменение переводит профиль в «Свои настройки»."),
        "upscaler" => ("Апскейлер", "FSR 3.1 / DLSS / XeSS или стандартный рендер игры"),
        "upscaler_mode" => ("Режим апскейлера", "Масштаб внутреннего рендера"),
        "upscaler_sharpening" => ("Резкость апскейлера", "Сила фильтра RCAS / CAS"),
        "upscaler_sharpener" => ("Фильтр резкости DLSS", "AMD RCAS или контрастный CAS"),
        "ray_reconstruction" => ("DLSS Ray Reconstruction", "Нейроденойзер отражений (RTX)"),
        "raw_reflections" => ("Отражения без обработки", "Показывает исходный результат отражений."),
        "frame_generation" => ("Генерация кадров", "Множитель кадров (2x / 3x / 4x)"),
        "frame_generator" => ("Генератор кадров", "MVFG (для GTX Pascal), FSR, DLSS или XeSS"),
        "reflex" => ("NVIDIA Reflex", "Снижение задержки ввода"),
        "frame_warp" => ("Reflex Frame Warp", "Требует совместимую RTX и масштабирование. Учитывает последнее движение камеры."),
        "frame_pacing" => ("Плавность вывода", "Выравнивает интервалы между кадрами. Может увеличить задержку ввода."),
        "sun_shadow_tile_cap" => ("Лимит тайла теней солнца", "Максимальный размер тайла карты теней"),
        "mirror_render_scale_cap" => ("Масштаб зеркал", "Ограничивает разрешение отражений в зеркалах."),
        "shadow_rendering" => ("Каскады теней солнца", "Все, только близкие или выключить дальние"),
        "texture_detail" => ("Детализация текстур (VRAM)", "Снижение мипов на 1–2 уровня для экономии видеопамяти"),
        "texture_sharpness" => ("Резкость текстур", "Регулирует чёткость мелких деталей на текстурах."),
        "anisotropic_filtering" => ("Анизотропная фильтрация", "Повышает чёткость поверхностей под углом."),
        "full_reflections" => ("Полные отражения", "Повышает качество отражений и нагрузку на видеокарту."),
        "draw_scale" => ("Дальность отрисовки (Draw Scale)", "Глобальный множитель дальности мира"),
        "crowd_density" => ("Плотность пешеходов", "Количество NPC на улицах"),
        "traffic_density" => ("Плотность трафика", "Количество машин на дорогах"),
        "motion_blur" => ("Размытие в движении", "Motion Blur камеры и объектов"),
        "depth_of_field" => ("Глубина резкости (DoF)", "Размытие фона и фокусировка"),
        "color_filter" => ("Цветовой фильтр", "Меняет цвета итогового изображения."),
        "vignette" => ("Виньетка", "Затемнение по углам экрана"),
        "aim_vignette" => ("Виньетка прицела", "Затемнение при прицеливании"),
        "dark_edges" => ("Тёмные края экрана", "Краевой градиент постпроцесса"),
        "heat_haze" => ("Марево жары", "Искажение воздуха от зноя"),
        "snow_mode" => ("Снег (Леонида)", "Включает встроенный снег на земле, крышах, авто и в Vice City + падающие хлопья (VI-Snow, MIT, 1.0.2.1)."),
        "rain_fix" => ("Исправление дождя", "Возвращает дождь в свободной игре и плавно сдвигает начало (не льёт при ясном небе)."),
        "weather_override" => ("Погода (свободная игра)", "Живое переключение типов погоды 1.0.2.1 (в миссиях работает сюжет). Включите Rain/Drizzle со снегом для снегопада."),
        "neural_rendering" => ("Нейрорендеринг", "Включает дополнительную обработку изображения."),
        "neural_rendering_scale" => ("Масштаб обработки", "Выбирает разрешение для обработки."),
        "neural_rendering_passes" => ("Число проходов", "Дополнительные проходы увеличивают нагрузку на видеокарту."),
        "neural_rendering_style" => ("Стиль обработки", "Выбирает способ обработки изображения."),
        "neural_rendering_strength" => ("Сила эффекта", "Определяет долю обработанного изображения."),
        "neural_rendering_detail" => ("Детализация", "Регулирует усиление мелких деталей."),
        "neural_rendering_local_tone" => ("Локальный тон", "Настраивает контраст отдельных участков сцены."),
        "neural_rendering_skin_detail" => ("Детали кожи", "Настраивает обработку текстуры кожи."),
        "neural_rendering_auto_mask" => ("Автомаска", "Ограничивает область применения обработки."),
        "neural_rendering_preset" => ("Профиль обработки", "Задаёт набор параметров нейрорендеринга."),
        "display_mode" => ("Режим окна", "Без рамок (Direct Flip) или стандартное окно"),
        "resolution" => ("Разрешение экрана", "Выходное разрешение рендера окна"),
        "frame_rate" => ("Лимит FPS", "Целевая частота кадров и шаг игровых часов"),
        "gamma" => ("Гамма", "Яркость и гамма-кривая изображения"),
        "hdr" => ("HDR10", "Вывод BT.2020 PQ (требуется HDR в Windows)"),
        "hdr_peak_brightness" => ("Пиковая яркость HDR", "Максимальная яркость дисплея в нитах."),
        "hdr_brightness" => ("Яркость HDR", "Регулирует общую яркость в режиме HDR."),
        "hdr_black_level" => ("Уровень чёрного", "Задаёт нижний предел яркости в режиме HDR."),
        "hdr_paper_white" => ("Белый цвет HDR", "Яркость обычного белого цвета в нитах."),
        "exposure" => ("Экспозиция", "Делает сцену светлее или темнее."),
        "lighting_preset" => ("Пресет освещения (День / Ночь)", "Живой пресет непрямого света ambient-live.txt"),
        "first_person" => ("Вид от первого лица", "Переключение камеры от первого лица"),
        "first_person_fov" => ("Угол обзора", "Поле зрения камеры от первого лица в градусах."),
        "menu_key" => ("Клавиша меню", "Открывает и закрывает настройки."),
        "first_person_key" => ("Клавиша камеры", "Переключает вид от первого лица."),
        "perf_overlay" => ("Статистика FPS", "Выберите объём данных на панели производительности."),
        "panel_scale" => ("Масштаб панели", "Меняет размер панели производительности."),
        "panel_key" => ("Клавиша панели", "Переключает панель производительности."),
        "panel_position" => ("Расположение панели", "Выберите угол экрана для статистики."),
        "menu_scale" => ("Размер меню", "Меняет размер окна настроек."),
        "overlay_opacity" => ("Непрозрачность", "Регулирует видимость фона интерфейса."),
        "perf_alerts" => ("Предупреждения", "Показывает сообщения о проблемах с производительностью."),
        "left_stick_sensitivity" => ("Левый стик", "Чувствительность левого стика."),
        "left_stick_curve" => ("Кривая левого стика", "Как отклонение левого стика влияет на движение."),
        "right_stick_sensitivity" => ("Правый стик", "Чувствительность правого стика."),
        "right_stick_curve" => ("Кривая правого стика", "Как отклонение правого стика влияет на поворот."),
        "scaling_mode" => ("Режим масштабирования движка", "Внутренний делитель рендера"),
        "taa" => ("Сглаживание TAA", "Уровень временного сглаживания"),
        "motion_blur_limit" => ("Лимит Motion Blur", "Максимальный радиус размытия"),
        "motion_blur_scale" => ("Сила Motion Blur", "Множитель эффекта размытия"),
        "frame_warp_reach" => ("Диапазон Frame Warp", "Максимальный угол коррекции кадра."),
        "sync_interval" => ("Вертикальная синхронизация", "Интервал V-Sync (0 = выкл)"),
        "directional_shadow_quality" => ("Качество теней солнца", "Детализация направленных теней"),
        "local_shadow_quality" => ("Качество локальных теней", "Тени от фонарей, фар и ламп"),
        "rt_directional_shadows" => ("RT-тени солнца", "Трассированные тени направленного света"),
        "rt_local_shadows" => ("RT-тени локальные", "Трассированные тени от фонарей"),
        "rt_lod_light_shadows" => ("RT-тени дальних огней", "Тени от LOD-источников света"),
        "rt_dynamic_shadows" => ("RT-динамические тени", "Трассированные тени движущихся объектов"),
        "bvh_quality" => ("Качество BVH-структур", "Детализация ускоряющей структуры сцены"),
        "directional_screen_space_shadow_quality" => ("Экранные тени солнца (SSSS)", "Контактные тени в экранном пространстве"),
        "world_height_shadow_quality" => ("Тени карты высот мира", "Глобальные тени от рельефа"),
        "shadow_alpha_shadow_quality" => ("Тени прозрачных объектов", "Качество теней листвы и сеток"),
        "shadow_alpha_tinted_shadows" => ("Цветные тени через стекло", "Окрашивание теней прозрачными материалами"),
        "shadow_grass_shadows" => ("Тени травы", "Затенение и отбрасывание теней травой"),
        "shadow_long_shadows" => ("Длинные тени", "Удлинённые тени на закате и рассвете"),
        "shadow_particle_shadows" => ("Тени частиц", "Тени от дыма и пыли"),
        "shadow_soft_shadows" => ("Мягкие тени", "Фильтрация краёв теней"),
        "global_illumination_quality" => ("Глобальное освещение (GI)", "Качество ScreenProbes / GI"),
        "volumetrics_quality" => ("Объёмные эффекты (туман/облака)", "Качество волюметрики атмосферы"),
        "lighting_quality" => ("Качество освещения", "Проходы локального и прямого света"),
        "volumetrics_lighting_quality" => ("Освещение тумана/облаков", "Качество объёмного рассеивания света"),
        "volumetrics_raymarch_resolution_unclamped" => ("Безлимитный реймарчинг тумана", "Не ограничивать разрешение лучей тумана"),
        "alpha_transmission" => ("Прозрачность листвы/стёкол", "Качество alpha-transmission проходов"),
        "subsurface_scatter_quality" => ("Подповерхностное рассеивание", "Качество кожи персонажей (SSS)"),
        "lens_flares_screen_res_div_exponent" => ("Делитель бликов линз", "Снижение разрешения эффекта бликов"),
        "timecycle_quality" => ("Качество времени суток", "Атмосферные переходы и небо"),
        "water_quality" => ("Качество воды", "Общий пресет рендера воды"),
        "reflection_quality" => ("Качество отражений", "Экранные и планарные отражения"),
        "mirror_quality" => ("Качество зеркал", "Отражения в зеркалах и стёклах"),
        "water_lighting_quality" => ("Освещение воды", "Каустика и свет на поверхности воды"),
        "water_reflection_res_x" => ("Отражения воды (ширина)", "Горизонтальное разрешение отражений воды"),
        "water_reflection_res_y" => ("Отражения воды (высота)", "Вертикальное разрешение отражений воды"),
        "water_reflection_ssr" => ("SSR-отражения воды", "Экранные отражения на воде"),
        "water_simulation_quality" => ("Физика волн воды", "Качество симуляции течений и брызг"),
        "water_surface_wave_sim_quality" => ("Поверхностные волны", "Детализация мелкой ряби"),
        "water_tessellation_quality" => ("Тесселяция воды", "Геометрическая сетка поверхности воды"),
        "ssro_sample_count" => ("Сэмплы отражений (SSRO)", "Число лучей экранных отражений"),
        "grass_lod" => ("Дальность травы (Grass LOD)", "Множитель отрисовки травы"),
        "lod_scale" => ("Масштаб LOD (детализация)", "Дистанция переключения моделей LOD"),
        "tex_lod_scale_global" => ("LOD текстур: глобальный", "Общий масштаб стриминга текстур"),
        "tex_lod_scale_mat_high" => ("LOD текстур: материалы High", "Масштаб текстур высокого приоритета"),
        "tex_lod_scale_mat_med" => ("LOD текстур: материалы Med", "Масштаб текстур среднего приоритета"),
        "tex_lod_scale_mat_low" => ("LOD текстур: материалы Low", "Масштаб текстур низкого приоритета"),
        "tex_lod_scale_buildings" => ("LOD текстур: здания", "Дальность чётких текстур зданий"),
        "tex_lod_scale_objects" => ("LOD текстур: объекты", "Дальность чётких текстур пропов"),
        "tex_lod_scale_hd" => ("LOD текстур: HD-модели", "Порог переключения HD-текстур"),
        "tex_lod_scale_orphan_hd" => ("LOD текстур: отдельные HD", "Порог для одиночных HD-активов"),
        "tex_lod_scale_lod" => ("LOD текстур: уровень LOD", "Масштаб дальних LOD-текстур"),
        "tex_lod_scale_slod1" => ("LOD текстур: SLOD 1", "Масштаб супер-дальних текстур 1"),
        "tex_lod_scale_slod2" => ("LOD текстур: SLOD 2", "Масштаб супер-дальних текстур 2"),
        "tex_lod_scale_slod3" => ("LOD текстур: SLOD 3", "Масштаб супер-дальних текстур 3"),
        "tex_lod_scale_slod4" => ("LOD текстур: SLOD 4", "Масштаб супер-дальних текстур 4"),
        "texture_quality" => ("Качество текстур", "Общий пресет разрешения текстур"),
        "texture_streaming_quality" => ("Качество стриминга текстур", "Скорость и агрессивность подгрузки"),
        "max_tex_upgrades_per_frame" => ("Апгрейдов текстур за кадр", "Лимит подгрузки текстур в одном кадре"),
        "manual_mip_bias" => ("Ручной MIP Bias", "Сдвиг чёткости текстур (− резче / + мягче)"),
        "decoration_resolution_shift" => ("Сдвиг разрешения декораций", "Снижение разрешения мелкого декора"),
        "small_cull_threshold" => ("Отсечение мелких объектов", "Чем выше значение, тем сильнее отсечение мелочи"),
        "imposter_quality" => ("Качество импостеров", "Спрайты очень дальних деревьев"),
        "sharpen_intensity" => ("Интенсивность резкости движка", "Встроенный фильтр резкости RAGE"),
        "particle_quality" => ("Качество частиц", "Дым, искры, брызги и взрывы"),
        "tree_quality" => ("Качество деревьев", "Детализация крон и стволов"),
        "vehicle_hd_count" => ("Лимит HD-машин в кадре", "Сколько авто держатся в высоком LOD"),
        "vehicle_lod_bias" => ("Сдвиг LOD транспорта", "Дальность детальных моделей машин"),
        "vehicle_max_texture_quality" => ("Макс. текстуры транспорта", "Потолок качества текстур автомобилей"),
        "damage_models_enabled" => ("Модели повреждений", "Деформация кузовов транспорта"),
        "ped_max_texture_quality" => ("Макс. текстуры пешеходов", "Потолок качества текстур NPC"),
        "ped_prop_max_texture_quality" => ("Макс. текстуры аксессуаров", "Очки, шляпы, сумки NPC"),
        "weapon_max_texture_quality" => ("Макс. текстуры оружия", "Потолок качества текстур оружия"),
        "hair_gpu_memory_budget" => ("Бюджет памяти волос", "Выделение VRAM под симуляцию прядей"),
        "hair_simulation_quality" => ("Качество симуляции волос", "Физика и тени волос персонажей"),
        "fur_display_quality" => ("Качество меха и шерсти", "Детализация меха животных и одежды"),
        "tree_tessellation_enabled" => ("Тесселяция деревьев", "Дополнительная геометрия коры"),
        "tessellation" => ("Тесселяция", "Геометрическая детализация поверхностей"),
        "pom_quality" => ("Parallax Occlusion Mapping", "Объёмный рельеф асфальта и стен"),
        "decal_quality" => ("Качество декалей", "Следы шин, пулевые отверстия, грязь"),
        "deepsurface_quality" => ("Детализация грунта/песка", "Следы на песке и грязи (DeepSurface)"),
        "map_msaa" => ("Сглаживание карты (MSAA)", "MSAA миникарты и карты мира"),
        "vrs_enabled" => ("Variable Rate Shading (VRS)", "Переменная частота затенения"),
        "async_compute_enabled" => ("Async Compute движка", "Использование compute-очереди игрой"),
        "transfer_queues_enabled" => ("Очереди переноса (Transfer)", "Использование Copy Queue движком"),
        "desired_fps" => ("Целевой FPS движка", "Внутренний таргет планировщика игры"),
        "graphics_quality_preset" => ("Базовый пресет графики", "Внутренний пресет движка (0–3)"),
        _ => return base,
    };
    Words { label, about }
}

pub(super) fn choice(key: &str, text: &'static str) -> Cow<'static, str> {
    Cow::Borrowed(match (key, text) {
        ("panel_key", "pageup") => "Page Up",
        ("panel_key", "pagedown") => "Page Down",
        ("panel_key", "scrolllock") => "Scroll Lock",
        ("panel_key", "printscreen") => "Print Screen",
        ("panel_key" | "menu_key" | "first_person_key", name) => {
            let mut label = name.to_owned();
            label[..1].make_ascii_uppercase();
            return label.into();
        }
        ("panel_position", "top-left") => "Top left",
        ("panel_position", "top-right") => "Top right",
        ("panel_position", "bottom-left") => "Bottom left",
        ("panel_position", "bottom-right") => "Bottom right",
        ("upscaler", "off") => "TAAU",
        // PascalVODKA's steps between Performance and Ultra performance.
        ("upscaler_mode", "0.4") => "40%",
        ("upscaler_mode", "0.45") => "45%",
        ("lighting_preset", "file") => "File",
        ("lighting_preset", "day / indoor") => "Day / indoor",
        ("lighting_preset", "night / contrast") => "Night / contrast",
        ("upscaler_sharpening", "1") => "1.0",
        ("texture_detail", "1 level down") => "Half",
        ("texture_detail", "2 levels down") => "Quarter",
        ("decoration_resolution_shift" | "lens_flares_screen_res_div_exponent", shift) => match shift {
            "0" => "Full",
            "1" => "Half",
            "2" => "Quarter",
            "3" => "1/8",
            "4" => "1/16",
            _ => shift,
        },
        ("resolution", _) => return text.replace('x', "×").into(),
        ("hdr_peak_brightness" | "hdr_paper_white", _) => return format!("{text} nits").into(),
        ("first_person_fov" | "frame_warp_reach", _) => return format!("{text}°").into(),
        (_, "dlss") => "DLSS",
        (_, "fsr") => "FSR",
        (_, "xess") => "XeSS",
        (_, "rcas") => "RCAS",
        (_, "cas") => "CAS",
        ("graphics_preset", id) => super::presets::GraphicsPreset::label(id),
        ("shadow_rendering", "all") => larp_overlay::tr("All", "Все"),
        ("shadow_rendering", "near") => larp_overlay::tr("Near (2)", "Ближние (2)"),
        ("shadow_rendering", "close") => larp_overlay::tr("Close (1)", "Ближняя (1)"),
        ("shadow_rendering", "off") => larp_overlay::tr("Off", "Выкл"),
        ("weather_override", "auto") => larp_overlay::tr("Auto (schedule)", "Авто (сезон)"),
        ("weather_override", "clear") => larp_overlay::tr("Clear", "Ясно"),
        ("weather_override", "drizzle") => larp_overlay::tr("Drizzle", "Морось"),
        ("weather_override", "rain") => larp_overlay::tr("Rain", "Дождь"),
        ("weather_override", "thunderstorm") => larp_overlay::tr("Thunderstorm", "Гроза"),
        ("weather_override", "hurricane") => larp_overlay::tr("Hurricane", "Ураган"),
        ("weather_override", "hail") => larp_overlay::tr("Hail (Winter)", "Град (зима)"),
        ("weather_override", "sandstorm") => larp_overlay::tr("Sandstorm", "Песчаная буря"),
        (_, "nis") => "NIS",
        (_, "off") => larp_overlay::tr("Off", "Выкл"),
        (_, "on") => larp_overlay::tr("On", "Вкл"),
        (_, "boost") => larp_overlay::tr("Boost", "Ускорение"),
        (_, "simple") => larp_overlay::tr("Simple", "Простой"),
        (_, "full") => larp_overlay::tr("Full", "Полный"),
        ("texture_sharpness", "sharp") => larp_overlay::tr("Sharp", "Чёткие"),
        ("texture_sharpness", "soft") => larp_overlay::tr("Soft", "Мягкие"),
        (_, "native") => larp_overlay::tr("Native", "Натив."),
        (_, "ultra quality") => larp_overlay::tr("Ultra quality", "Ультра качество"),
        (_, "quality") => larp_overlay::tr("Quality", "Качество"),
        (_, "balanced") => larp_overlay::tr("Balanced", "Баланс"),
        (_, "performance") => larp_overlay::tr("Performance", "Произв."),
        (_, "ultra performance") => larp_overlay::tr("Ultra performance", "Ультра произв."),
        (_, "borderless") => larp_overlay::tr("Borderless", "Без рамок"),
        (_, "windowed") => larp_overlay::tr("Windowed", "В окне"),
        ("neural_rendering_style", "natural") => larp_overlay::tr("Natural", "Натуральный"),
        ("neural_rendering_style", "standard") => larp_overlay::tr("Standard", "Стандартный"),
        ("neural_rendering_style", "cinematic") => larp_overlay::tr("Cinematic", "Кино"),
        (_, "linear") => larp_overlay::tr("Linear", "Линейная"),
        (_, "quadratic") => larp_overlay::tr("Quadratic", "Квадратичная"),
        (_, "auto") => larp_overlay::tr("Auto", "Авто"),
        (_, "always") => larp_overlay::tr("Always", "Всегда"),
        (_, "low") => larp_overlay::tr("Low", "Низкое"),
        (_, "medium") => larp_overlay::tr("Medium", "Среднее"),
        (_, "high") => larp_overlay::tr("High", "Высокое"),
        (_, "ultra") => larp_overlay::tr("Ultra", "Ультра"),
        _ => text,
    })
}

pub(super) fn kind(def: &Setting) -> Kind {
    match def.choices {
        _ if def.key == "resolution" => Kind::Fixed,
        [a, b] if (a.text, b.text) == ("off", "on") => Kind::Switch,
        _ => entry(def.key).map_or(Kind::Stepper, |e| e.kind),
    }
}

pub(super) fn order(def: &Setting) -> Vec<usize> {
    let mut indices: Vec<_> = (0..def.choices.len()).collect();
    // Identifiers follow launcher order, not numeric magnitude.
    if matches!(def.key, "graphics_preset" | "shadow_rendering" | "weather_override" | "neural_rendering_style" | "panel_key" | "menu_key" | "first_person_key") {
        return indices;
    }
    indices.sort_unstable_by(|&a, &b| def.choices[a].value.total_cmp(&def.choices[b].value));
    if entry(def.key).is_some_and(|e| e.descending) {
        indices.reverse();
    }
    // The game encodes full resolution as zero, before all the fractions.
    if def.key == "scaling_mode" {
        indices.rotate_left(1);
    }
    indices
}

pub(super) fn relevant(key: &str, value: &dyn Fn(&str) -> f64) -> bool {
    entry(key).is_none_or(|e| (e.visible)(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::controls;

    #[test]
    fn every_setting_and_control_appears_once_with_short_distinct_copy() {
        let mut expected: Vec<_> = definitions()
            .filter(|s| (!s.at_launch() && !s.ini_only()) || s.key == "resolution")
            .map(|s| Item::Option(s.key))
            .collect();
        expected.extend([
            Id::AimSensitivity, Id::StickSensitivity, Id::InvertY, Id::SprintMode, Id::KeyboardDriving,
            Id::VehicleAutoCenter, Id::NativeActions,
            Id::WheelWeaponSwitch, Id::AutoPadLayout,
            Id::PromptStyle, Id::ResetDefaults,
        ].map(Item::Control));
        expected.extend((0..mnk::CONTROLS.len()).map(|i| Item::Control(Id::Bind(i))));

        for tab in Tab::ALL {
            let mut labels = std::collections::HashSet::new();
            for &item in groups(tab).iter().flat_map(|g| g.items) {
                let at = expected.iter().position(|&i| i == item)
                    .unwrap_or_else(|| panic!("unknown or repeated row {item:?} in {tab:?}"));
                expected.swap_remove(at);
                let (label, about) = match item {
                    Item::Option(key) => {
                        let w = words(key);
                        (w.label, w.about)
                    }
                    Item::Control(id) => controls::words(id),
                };
                assert!((1..=34).contains(&label.chars().count()), "{tab:?}: {label}");
                assert!((1..=200).contains(&about.chars().count()), "{label}: {about}");
                assert!(labels.insert(label), "duplicate {label} in {tab:?}");
            }
        }
        assert!(expected.is_empty(), "missing rows: {expected:?}");
    }

    #[test]
    fn controls_match_the_actual_ranges() {
        for def in definitions() {
            if let [off, on] = def.choices && (off.text, on.text) == ("off", "on") {
                assert_eq!(kind(def), Kind::Switch, "{}", def.key);
            } else if def.choices.iter().all(|c| c.text.ends_with('%')) {
                assert_eq!(kind(def), Kind::Slider, "{}", def.key);
            }
        }
        let control = |key: &str| kind(definitions().find(|s| s.key == key).unwrap());
        assert_eq!(control("resolution"), Kind::Fixed);
        assert_eq!(control("rt_directional_shadows"), Kind::Stepper);
        assert_eq!(control("first_person_fov"), Kind::Slider);
        assert_eq!(choice("upscaler", "off"), "TAAU");
        assert_eq!(choice("hdr_paper_white", "150"), "150 nits");
        assert_eq!(choice("first_person_fov", "90"), "90°");
    }

    #[test]
    fn all_choices_are_reachable_and_right_increases_detail() {
        for def in definitions() {
            let mut indices = order(def);
            indices.sort_unstable();
            assert_eq!(indices, (0..def.choices.len()).collect::<Vec<_>>(), "{}", def.key);
        }
        let steps = |key: &str| {
            let def = definitions().find(|s| s.key == key).unwrap();
            order(def).into_iter().map(|i| choice(key, def.choices[i].text)).collect::<Vec<_>>()
        };
        assert_eq!(steps("texture_detail"), ["Quarter", "Half", "Full"]);
        assert_eq!(steps("texture_sharpness"), ["Off", "Soft", "Sharp"]);
        assert_eq!(steps("upscaler_mode"), [
            "Ultra performance", "40%", "45%", "Performance", "Balanced", "Quality", "Ultra quality", "Native",
        ]);
        assert_eq!(steps("lighting_preset"), ["File", "Day / indoor", "Night / contrast"]);
        assert_eq!(steps("neural_rendering_scale"), ["25%", "50%", "75%", "100%"]);
        assert_eq!(steps("neural_rendering_passes"), ["1x", "2x", "3x"]);
        assert_eq!(steps("neural_rendering_style"), ["Natural", "Standard", "Cinematic"]);
        assert_eq!(steps("neural_rendering_strength"), ["20%", "40%", "60%", "80%", "100%"]);
        assert_eq!(steps("neural_rendering_skin_detail"), ["Auto", "0%", "25%", "50%", "75%", "100%"]);
        assert_eq!(steps("neural_rendering_auto_mask"), ["Off", "On"]);
        assert_eq!(steps("panel_key"), [
            "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F11", "F12", "Insert",
            "Home", "End", "Page Up", "Page Down", "Pause", "Scroll Lock", "Print Screen", "Off",
        ]);
        assert_eq!(steps("perf_alerts"), ["Off", "Auto", "Always"]);
        assert_eq!(steps("display_mode"), ["Windowed", "Borderless"]);
        let scales = steps("scaling_mode");
        assert_eq!(scales[0], "1/2");
        assert_eq!(scales.last().unwrap(), "1/1");
    }

    #[test]
    fn visibility_follows_effective_values() {
        for def in definitions().filter(|d| d.key.starts_with("neural_rendering_")) {
            assert!(!relevant(def.key, &|_| 0.0), "{}", def.key);
            assert!(relevant(def.key, &|key| if key == "neural_rendering" { 1.0 } else { 0.0 }), "{}", def.key);
        }
        for (key, parent, shown_when_on) in [
            ("upscaler_mode", "upscaler", true),
            ("upscaler_sharpening", "upscaler", true),
            ("scaling_mode", "upscaler", false),
            ("frame_generator", "frame_generation", true),
            ("gamma", "hdr", false),
            ("hdr_peak_brightness", "hdr", true),
            ("hdr_brightness", "hdr", true),
            ("hdr_black_level", "hdr", true),
            ("hdr_paper_white", "hdr", true),
            ("first_person_fov", "first_person", true),
            ("motion_blur_limit", "motion_blur", true),
            ("motion_blur_scale", "motion_blur", true),
            ("frame_warp_reach", "frame_warp", true),
        ] {
            for value in [0.0, 1.0] {
                let shown = relevant(key, &|read| {
                    assert_eq!(read, parent, "{key}");
                    value
                });
                assert_eq!(shown, (value > 0.0) == shown_when_on, "{key} with {parent} = {value}");
            }
        }
        // Only DLSS has Ray Reconstruction, so other cards never see it.
        for upscaler in [0.0, 1.0, 2.0, 3.0] {
            for reconstruction in [0.0, 1.0] {
                let shown = relevant("raw_reflections", &|key| match key {
                    "upscaler" => upscaler,
                    "ray_reconstruction" => reconstruction,
                    _ => panic!("unexpected dependency {key}"),
                });
                assert_eq!(shown, upscaler == 1.0 && reconstruction == 1.0);
            }
        }
        for upscaler in [0.0, 1.0, 2.0, 3.0] {
            for strength in [0.0, 0.1] {
                let shown = relevant("upscaler_sharpener", &|key| match key {
                    "upscaler" => upscaler,
                    "upscaler_sharpening" => strength,
                    _ => panic!("unexpected dependency {key}"),
                });
                assert_eq!(shown, upscaler > 0.0 && strength > 0.0);
            }
        }
    }
}
