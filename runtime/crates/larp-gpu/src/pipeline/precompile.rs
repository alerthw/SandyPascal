//! Headless preparation of recorded gameplay PSOs through the runtime's own builder and cache.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use super::{blobs, created, host::HostPipeline, make, manifest, samplers};

const MIN_FREE_BYTES: u64 = 6 << 30;

/// Compiles the gameplay PSOs recorded by a previous run on this cache.
pub fn prepare_pipelines(
    jobs: Option<usize>,
    limit: Option<usize>,
    mesh_only: bool,
) -> anyhow::Result<()> {
    let directory =
        blobs::dir().ok_or_else(|| anyhow::anyhow!("pipeline cache path is missing"))?;
    anyhow::ensure!(
        has_disk_room(directory)?,
        "less than 6 GiB free on the pipeline cache volume"
    );
    let records = created::list();
    anyhow::ensure!(
        !records.is_empty(),
        "no recorded pipeline descriptions in {}",
        directory.display()
    );
    let containers = created::containers();
    anyhow::ensure!(
        !containers.is_empty(),
        "no recorded shader containers in {}",
        directory.display()
    );

    let host =
        crate::host::host().ok_or_else(|| anyhow::anyhow!("D3D12 host initialization failed"))?;
    crate::descriptor::host::probe_view_limit();
    let meshemu = crate::meshemu::patch();
    if mesh_only {
        anyhow::ensure!(
            !host.mesh_shaders() || meshemu,
            "mesh-only warming requires the software mesh path or meshemu proxy"
        );
    } else {
        manifest::load();
    }

    let marked_quads = created::quads();
    let quad_targets: HashSet<_> = records
        .iter()
        .filter(|r| !marked_quads.is_empty() && marked_quads.contains(&r.key()))
        .filter_map(|r| Some(r.graphics()?.target_set()))
        .collect();
    let variants: Vec<_> = records
        .iter()
        .filter(|record| !mesh_only || record.shaders.iter().any(|(stage, _)| *stage == "mesh"))
        .flat_map(|record| {
            let needs_quad = !quad_targets.is_empty()
                && record
                    .graphics()
                    .is_some_and(|g| quad_targets.contains(&g.target_set()));
            std::iter::once((record, false)).chain(needs_quad.then_some((record, true)))
        })
        .take(limit.unwrap_or(usize::MAX))
        .collect();

    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let workers = super::compile_slots(jobs.unwrap_or(logical).clamp(1, 24)).min(variants.len());
    let total = variants.len();
    anyhow::ensure!(total != 0, "no matching recorded pipeline descriptions");
    let scope = if mesh_only { "mesh only" } else { "all" };
    println!("Recorded PSOs ({scope}, meshemu={meshemu}): {total}; workers: {workers}");
    println!("Pipeline cache: {}", directory.display());
    println!("PSO 0/{total}");
    let _ = std::io::stdout().flush();

    let next = AtomicUsize::new(0);
    let done = Mutex::new([0_usize; 4]);
    let stop = AtomicBool::new(false);
    let cache_names = Mutex::new(HashSet::new());
    std::thread::scope(|scope| {
        let (stop, next, done, variants, containers, cache_names) =
            (&stop, &next, &done, &variants, &containers, &cache_names);
        for worker in 0..workers {
            scope.spawn(move || {
                blobs::waits_for_room();
                while !stop.load(Relaxed) {
                    let index = next.fetch_add(1, Relaxed);
                    let Some(&(record, quad)) = variants.get(index) else { break };
                    if index.is_multiple_of(64) {
                        if let Err(error) = unsafe { host.device.GetDeviceRemovedReason() } {
                            eprintln!("PSO compiler: D3D12 device removed ({error})");
                            stop.store(true, Relaxed);
                            break;
                        }
                        match has_disk_room(directory) {
                            Ok(true) => {},
                            result => {
                                match result {
                                    Ok(false) => eprintln!("PSO compiler: less than 6 GiB free on the cache volume"),
                                    Err(error) => eprintln!("PSO compiler: could not check cache disk space ({error})"),
                                    _ => unreachable!(),
                                }
                                stop.store(true, Relaxed);
                                break;
                            }
                        }
                    }
                    make::wait_for_commit_headroom(worker, || !stop.load(Relaxed));
                    if stop.load(Relaxed) { break; }
                    let (outcome, name) = compile(record, containers, quad, mesh_only);
                    if mesh_only && let Some(name) = name {
                        cache_names.lock().unwrap_or_else(|e| e.into_inner()).insert(name);
                    }
                    let mut counts = done.lock().unwrap_or_else(|e| e.into_inner());
                    counts[outcome as usize] += 1;
                    let completed: usize = counts.iter().sum();
                    if completed.is_multiple_of(128) || completed == total {
                        println!("PSO {completed}/{total} ({:} prepared, {:} cached, {:} refused, {:} missing shaders)", counts[0], counts[1], counts[2], counts[3]);
                        let _ = std::io::stdout().flush();
                    }
                }
            });
        }
    });
    anyhow::ensure!(
        blobs::wait_for_writes(Duration::from_secs(30)),
        "timed out waiting for PSO cache writes"
    );
    if mesh_only {
        let names = cache_names.into_inner().unwrap_or_else(|e| e.into_inner());
        let absent = names.iter().filter(|name| !blobs::on_disk(name)).count();
        println!(
            "Verified mesh graphics blobs: {}/{} on disk{}",
            names.len() - absent,
            names.len(),
            if meshemu { " (meshemu proxy active)" } else { "" }
        );
        if !meshemu {
            anyhow::ensure!(
                absent == 0,
                "{absent} mesh graphics blobs are still missing"
            );
        }
    } else if let Some(result) = manifest::flush() {
        result?;
    }
    println!("PSO blobs written: {}", blobs::written());
    anyhow::ensure!(
        !stop.load(Relaxed),
        "PSO compilation stopped early; written blobs are available on the next run"
    );
    Ok(())
}

enum Outcome {
    Prepared,
    Cached,
    Refused,
    Missing,
}

fn compile(
    record: &created::Listed,
    containers: &HashMap<String, Vec<u8>>,
    quad: bool,
    mesh_only: bool,
) -> (Outcome, Option<String>) {
    let graphics = record.graphics();
    let key = make::key_of(
        record
            .shaders
            .iter()
            .map(|(stage, hash)| (*stage, hash.as_str())),
        graphics.as_deref(),
    );
    let key = if quad { make::quad_key(&key) } else { key };
    let mesh = record.shaders.iter().any(|(stage, _)| *stage == "mesh");
    if !mesh
        && manifest::mode() == manifest::Mode::On
        && manifest::expected(&key).is_some_and(|name| blobs::on_disk(&name))
    {
        return (Outcome::Cached, None);
    }
    let Some(shaders): Option<Vec<_>> = record
        .shaders
        .iter()
        .map(|(stage, hash)| {
            containers
                .get(hash)
                .map(|bytes| super::shader(stage, bytes))
        })
        .collect()
    else {
        return (Outcome::Missing, None);
    };
    blobs::take_last_name();
    samplers::take_run_own();
    let (made, passed) = blobs::unless_on_disk(true, || {
        HostPipeline::new(&shaders, graphics.as_deref(), quad)
    });
    if made.is_none() && !passed {
        return (Outcome::Refused, None);
    }
    let name = blobs::take_last_name();
    if !mesh_only {
        manifest::note(&key, name, samplers::take_run_own());
        return (
            if passed {
                Outcome::Cached
            } else {
                Outcome::Prepared
            },
            None,
        );
    }
    (
        if passed {
            Outcome::Cached
        } else {
            Outcome::Prepared
        },
        name,
    )
}

fn has_disk_room(path: &Path) -> std::io::Result<bool> {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0_u64;
    // SAFETY: the string is nul-terminated and `free` is writable.
    let checked = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &raw mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if checked == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(free >= MIN_FREE_BYTES)
    }
}
