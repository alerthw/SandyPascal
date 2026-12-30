//! Run alone in a fresh process. Supply an unmodified compute container with
//! no replacement via LARP_TEST_COMPUTE_CONTAINER, and the usual replacement
//! directory via LARP_SHADER_REPLACE. All cache files are test-owned.

use crate::shader_cache as cache;
use std::fs;

#[test]
#[ignore = "requires a D3D12 adapter and a private compute shader fixture"]
fn failed_publication_survives_preparation_and_live_shader_use() {
    let fixture = std::env::var_os("LARP_TEST_COMPUTE_CONTAINER").expect("compute fixture path");
    let bytes = fs::read(fixture).unwrap();
    let hash = blake3::hash(&bytes).to_hex();
    let root = std::env::temp_dir().join(format!("larp-pso-cache-test-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let dir = root.join("shaders");
    cache::use_shader_cache(dir.clone());
    crate::shader_replace::open().unwrap();
    let device = cache::pipeline_host().unwrap();
    assert_eq!(cache::store_failures(), 0);
    assert_eq!(cache::stats(), (0, 0));

    // Force a publication error after opening the cache without changing
    // drive permissions or simulating a translation failure.
    fs::remove_dir(&dir).unwrap();
    fs::File::create_new(&dir).unwrap();
    let prepare = || {
        super::shader_for_preparation(&bytes, &hash[..16], cache::warm_container(&bytes)).unwrap()
    };
    let prepared = prepare();
    device.compute_pipeline(&prepared).unwrap();
    assert_eq!(cache::store_failures(), 1);
    assert_eq!(cache::stats(), (0, 1));

    let live = super::shader("compute", &bytes);
    let expected = prepared.dxil.as_slice();
    assert_eq!(&*live.dxil_bytes(false, false).unwrap(), expected);
    assert_eq!(cache::store_failures(), 2);
    assert_eq!(live.shed_dxil_if_safe(false), None);
    assert_eq!(&*live.dxil_bytes(false, false).unwrap(), expected);
    assert_eq!(cache::stats(), (0, 2));

    fs::remove_file(&dir).unwrap();
    fs::create_dir(&dir).unwrap();
    assert_eq!(prepare().dxil, expected);
    assert_eq!(cache::stats(), (0, 3));
    assert_eq!(live.shed_dxil_if_safe(false), Some(expected.len() as u64));
    assert_eq!(&*live.dxil_bytes(false, false).unwrap(), expected);
    assert_eq!(cache::stats().1, 3);
    assert!(cache::stats().0 >= 1);
    assert_eq!(cache::store_failures(), 2);
    fs::remove_dir_all(root).unwrap();
}

/// The title's filter over time of its water's mirror, whose container's path is in
/// LARP_TEST_WATER_CONTAINER: bound as our pass after it (`crate::water_calm`) reads it.
/// LARP_TEST_WATER_OUT names a file for the translation, to run both beside each other.
/// LARP_SHADER_REPLACE has to name a folder (an empty one will do): there is none beside a test.
#[test]
#[ignore = "requires a D3D12 adapter and a private compute shader fixture in LARP_TEST_WATER_CONTAINER"]
fn the_titles_filter_is_bound_as_ours_reads_it() {
    let bytes = std::fs::read(std::env::var_os("LARP_TEST_WATER_CONTAINER").expect("the container's path")).unwrap();
    crate::shader_replace::open().unwrap();
    let shader = super::shader("compute", &bytes);
    let host = &shader.translated().unwrap().host;
    println!(
        "user {:?}\ncbvs {:?} {:?}\nraw {:?} {:?}\nviews {:?} bundle {}\nuavs {:?} {:?}\nshifts {} {}",
        host.user_data, host.root_cbvs, host.promoted_cbvs, host.root_srvs, host.promoted_srvs, host.promoted_table_srvs,
        host.promoted_bundle, host.root_uavs, host.promoted_table_uavs, host.raw_uav_shift_base, host.packed_shifts,
    );
    if let Some(out) = std::env::var_os("LARP_TEST_WATER_OUT") {
        std::fs::write(out, shader.dxil_bytes(false, false).unwrap()).unwrap();
    }
    assert!(crate::water_calm::bound_as_read(host));
    let made = super::host::HostPipeline::new(&[shader], None, false).expect("the title's pipeline");
    assert!(made.calm.is_some(), "our pass on its root signature");
}
