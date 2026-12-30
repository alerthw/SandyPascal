//! Camera motion of the virtual image seen in a local planar mirror.
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use crate::host::HostList;
use super::{Guides, View, convert, hit, water};

pub(super) const SOURCE: &str = include_str!("motion.hlsl");

pub(crate) fn enabled() -> bool {
    asked() && hit::enabled()
}

/// Whether the pass is made: also with raw reflections, which can end within a run.
pub(super) fn asked() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::enabled_by_default("LARP_RR_SPECULAR_MOTION")) && hit::asked()
}

/// Owned by the context's RR feature. Recreating it discards history,
/// even when the dispatch index is continuous across the recreation.
#[derive(Default)]
pub(crate) struct History {
    previous: Option<(u64, View)>,
    pool: hit::Pool,
    last_probe: Option<Instant>,
}

pub(crate) struct Inputs<'a> {
    pub dispatch: u64,
    pub reset: bool,
    pub render: [u32; 2],
    pub projection: Option<[[f32; 4]; 4]>,
    pub scale: [f32; 2],
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub glass: Option<(&'a ID3D12Resource, DXGI_FORMAT)>,
}

// Each row gives one previous camera coordinate from current view xyz1.
// Subtract the eyes before projecting to preserve small translations.
fn relative(current: View, previous: View) -> [[f32; 4]; 3] {
    std::array::from_fn(|i| {
        let axis = previous.view_to_world[i];
        std::array::from_fn(|j| {
            (0..3).map(|k| {
                let x = if j == 3 { current.position[k] - previous.position[k] } else { current.view_to_world[j][k] };
                axis[k] * x
            }).sum()
        })
    })
}

fn previous(history: Option<(u64, View)>, dispatch: u64, reset: bool) -> Option<View> {
    let (last, view) = history?;
    (!reset && last.checked_add(1) == Some(dispatch)).then_some(view)
}

#[derive(Clone, Copy, Default)]
pub(super) struct Probe {
    pub frame: u64,
    pub has_mask: bool,
    pub samples: usize,
    pub reflection_pct: f32,
    pub reflection_weight_pct: f32,
    pub glossy_dry: usize,
    pub dry_fallback_pct: Option<f32>,
    pub wet: usize,
    pub masked: usize,
    pub max: f32,
}

static LATEST: Mutex<Option<Probe>> = Mutex::new(None);

pub(super) fn probe() -> Option<Probe> {
    *LATEST.lock().unwrap_or_else(|e| e.into_inner())
}

struct Samples {
    frame: u64,
    has_mask: bool,
    values: Vec<[f32; 2]>,
}

impl Samples {
    fn summary(&self) -> Option<Probe> {
        // A negative weight means the readback never landed.
        if self.values.first()?[1] < 0.0 {
            return None;
        }
        let mut result = Probe {
            frame: self.frame, has_mask: self.has_mask, samples: self.values.len(), ..Probe::default()
        };
        let (mut used, mut weight_sum, mut rejected) = (0usize, 0.0, 0usize);
        for &[layer, weight] in &self.values {
            used += usize::from(weight > 0.0);
            weight_sum += weight;
            if layer >= 0.0 {
                result.wet += 1;
                result.masked += usize::from(layer > 0.1);
                result.max = result.max.max(layer);
            } else if layer == -1.0 {
                result.glossy_dry += 1;
                rejected += usize::from(weight == 0.0);
            }
        }
        result.reflection_pct = 100.0 * used as f32 / result.samples as f32;
        result.reflection_weight_pct = 100.0 * weight_sum / result.samples as f32;
        if result.glossy_dry != 0 {
            result.dry_fallback_pct = Some(100.0 * rejected as f32 / result.glossy_dry as f32);
        }
        Some(result)
    }
}

impl Drop for Samples {
    fn drop(&mut self) {
        if let Some(sample) = self.summary() {
            let mut latest = LATEST.lock().unwrap_or_else(|e| e.into_inner());
            if latest.is_none_or(|old| old.frame < sample.frame) {
                *latest = Some(sample);
            }
        }
    }
}

fn read_probe(list: &HostList, device: &ID3D12Device, texture: &ID3D12Resource, frame: u64, has_mask: bool) {
    let rest = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
    let transition = |from, to| {
        // SAFETY: the probe is private to this list and at shader rest after the pass.
        unsafe { list.list.ResourceBarrier(&[crate::host::transition(texture, from, to)]) };
    };
    transition(rest, D3D12_RESOURCE_STATE_COPY_SOURCE);
    let copy = crate::capture::read_back(device, &list.list, texture);
    transition(D3D12_RESOURCE_STATE_COPY_SOURCE, rest);
    if let Some((buffer, footprint)) = copy {
        let w = footprint.Footprint.Width as usize;
        let h = footprint.Footprint.Height as usize;
        let mut samples = Box::new(Samples { frame, has_mask, values: vec![[0., -1.]; w * h] });
        // The list owns the vector through readback. Its allocation never
        // moves or resizes. Drop publishes only after retirement, without a wait.
        let dst = samples.values.as_mut_ptr().cast();
        list.hold(samples);
        let row = w * std::mem::size_of::<[f32; 2]>();
        list.defer_read_back(buffer, dst, [row, h, row]);
    }
}

impl History {
    pub(crate) fn record(&mut self, list: &HostList, guides: &Guides, input: Inputs<'_>) -> Option<ID3D12Resource> {
        if !enabled() || list.compute || !guides.converted || guides.specular_mv.is_some() {
            return None;
        }
        let old = previous(self.previous.take(), input.dispatch, input.reset);
        let current = guides.view.filter(|v| v.scale.iter().all(|s| s.is_finite() && *s > 0.0));
        self.previous = current.map(|view| (input.dispatch, view));
        let hit = guides.hit.as_ref()?;
        let host = crate::host::host()?;
        let made = convert::made_for_map(&host.device).ok()?;
        let pso = made.motion.as_ref().map_err(|why| super::said_once(why.clone())).ok()?;
        let [w, h] = input.render;
        // SAFETY: these are the same live inputs borrowed for NGX.
        let (depth, vectors) = unsafe { (input.depth.GetDesc(), input.vectors.GetDesc()) };
        let depth_format = water::depth_view(&depth)?;
        if [depth, vectors].iter().any(|d| d.Width < u64::from(w) || d.Height < h)
            || vectors.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || vectors.DepthOrArraySize != 1
            || vectors.SampleDesc.Count != 1 || vectors.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        {
            return None;
        }
        let vector_format = match vectors.Format {
            DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => DXGI_FORMAT_R16G16_FLOAT,
            DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => DXGI_FORMAT_R32G32_FLOAT,
            _ => return None,
        };
        let water = guides.water.as_ref();
        let mut words = [0u32; 24];
        words[0] = w;
        words[1] = h;
        words[2] = u32::from(guides.check.hit.is_some()) | (u32::from(guides.check.water_hit.is_some()) << 1)
            | (u32::from(water.is_some()) << 2);
        words[3] = water.map_or(0, |w| w.turn);
        if let (Some(now), Some(before), Some(proj)) = (current, old, input.projection)
            && input.scale.iter().all(|s| s.is_finite() && *s != 0.0)
        {
            words[2] |= 8;
            words[4..6].copy_from_slice(&input.scale.map(f32::to_bits));
            words[6..8].copy_from_slice(&[proj[2][2].to_bits(), proj[3][2].to_bits()]);
            words[8..10].copy_from_slice(&now.scale.map(f32::to_bits));
            words[10..12].copy_from_slice(&before.scale.map(f32::to_bits));
            for (row, dst) in relative(now, before).iter().zip(words[12..].chunks_exact_mut(4)) {
                dst.copy_from_slice(&row.map(f32::to_bits));
            }
        }
        let output = self.pool.output(list, input.render)?;
        let table = convert::Table::new(list, &host.device).ok()?;
        table.srv(0, Some(&guides.normals), DXGI_FORMAT_R16G16B16A16_FLOAT);
        table.srv(1, Some(input.depth), depth_format);
        table.srv(2, Some(input.vectors), vector_format);
        table.srv(3, Some(hit), DXGI_FORMAT_R16_FLOAT);
        table.srv(4, water.map(|w| &w.surface), water::SURFACE);
        table.srv(5, water.map(|w| &w.depth), water::DEPTH);
        table.srv(6, input.glass.map(|g| g.0), input.glass.map_or(DXGI_FORMAT_R8_UNORM, |g| g.1));
        table.uav(0, Some(&output), DXGI_FORMAT_R16G16_FLOAT);
        list.keep(input.vectors);
        list.keep(input.depth);
        if let Some((glass, _)) = input.glass {
            list.keep(glass);
        }
        let sample = if super::checking() && self.last_probe.is_none_or(|t| t.elapsed().as_secs() >= 1) {
            self.last_probe = Some(Instant::now());
            let size = input.render.map(|n| n.div_ceil(16));
            convert::create_texture(&host.device, size, DXGI_FORMAT_R32G32_FLOAT).ok()
        } else {
            None
        };
        if super::checking() {
            table.uav(1, sample.as_ref(), DXGI_FORMAT_R32G32_FLOAT);
        }
        if let Some(texture) = sample {
            words[2] |= 16;
            convert::run(list, (&made.root, pso), &table, &words, &[&output, &texture]);
            read_probe(list, &host.device, &texture, guides.check.frame, input.glass.is_some());
        } else {
            convert::run(list, (&made.root, pso), &table, &words, &[&output]);
        }
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eye(x: f32, yaw: f32) -> View {
        let (s, c) = yaw.sin_cos();
        let axes = [[c, 0., -s, 0.], [0., 1., 0., 0.], [s, 0., c, 0.], [x, 0., 0., 1.]];
        View { view_to_world: axes, world_to_view: [[0.; 4]; 4], position: [x, 0., 0.], scale: [1., 1.] }
    }

    // Centre pixel on a 200 px wide sensor. Mirror at z=-2, object
    // reflected behind it, so the projection is at z=-(2+travel).
    fn shift(now: View, before: View, travel: f32) -> f32 {
        let p = if travel == 65504. { [0., 0., -1., 0.] } else { [0., 0., -2. - travel, 1.] };
        let [x, _, z] = relative(now, before).map(|row| row.iter().zip(p).map(|(a, b)| a * b).sum::<f32>());
        100. * x / -z
    }

    #[test]
    fn flat_mirror_and_sideways_translation() {
        let fixed = eye(0., 0.);
        assert_eq!(shift(fixed, fixed, 3.), 0.);
        assert_eq!(shift(eye(1., 0.), fixed, 3.), 20.);
        assert_eq!(shift(eye(1., 0.), fixed, 0.), 50.);
    }

    #[test]
    fn pure_turn_is_independent_of_distance_and_sky_ignores_translation() {
        let old = eye(0., 0.);
        let turn = eye(0., std::f32::consts::FRAC_PI_4);
        for d in [0., 10., 65504.] {
            assert!((shift(turn, old, d) + 100.).abs() < 0.001);
        }
        assert_eq!(shift(eye(1., 0.), old, 65504.), 0.);
    }

    #[test]
    fn no_history_after_cut_or_gap() {
        let first = Some((4, eye(0., 0.)));
        assert!(previous(None, 1, false).is_none());
        assert!(previous(first, 5, true).is_none());
        assert!(previous(first, 6, false).is_none());
        assert!(previous(first, 5, false).is_some());
    }

    #[test]
    fn motion_shader_compiles() {
        for check in [0, 1] {
            let shader = format!("#define RR_CHECK {check}\n{SOURCE}");
            crate::host::compile(&shader, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        }
    }

    #[test]
    fn mask_probe_counts_only_confirmed_water() {
        let mut samples = Samples { frame: 0, has_mask: true, values: vec![[0., -1.]; 5] };
        assert!(samples.summary().is_none());
        samples.values = vec![[-2., 0.], [0., 0.], [0.1, 1.], [0.11, 0.], [0.8, 1.]];
        let probe = samples.summary().unwrap();
        assert_eq!((probe.wet, probe.masked, probe.max), (4, 2, 0.8));
        assert_eq!(probe.dry_fallback_pct, None);
        samples.values.clear();
    }

    #[test]
    fn motion_probe_distinguishes_blends_and_full_fallback_without_water_or_mask() {
        let mut samples = Samples {
            frame: 0, has_mask: false, values: vec![[-1., 0.], [-1., 0.5], [-2., 0.], [-2., 0.]],
        };
        let probe = samples.summary().unwrap();
        assert_eq!((probe.samples, probe.glossy_dry, probe.wet), (4, 2, 0));
        assert_eq!((probe.reflection_pct, probe.reflection_weight_pct), (25., 12.5));
        assert_eq!(probe.dry_fallback_pct, Some(50.));
        samples.values[1][1] = 0.;
        let probe = samples.summary().unwrap();
        assert_eq!((probe.reflection_pct, probe.dry_fallback_pct), (0., Some(100.)));
        samples.values.clear();
    }
}
