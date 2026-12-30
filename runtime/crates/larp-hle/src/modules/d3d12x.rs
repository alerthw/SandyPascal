//! `d3d12_xs.dll`: virtual memory setup, device creation, root signature
//! serialization. The device and everything it creates live in
//! `larp-gpu`.

use std::ffi::c_void;

use larp_gpu::device;
use larp_gpu::object::{HRESULT, Iid, Object};

use crate::{HleExport, HleModule};

/// Device creation; first hands the device the title's general allocator
/// (`XMemAlloc`, which honours the title's hooks) for resource memory.
extern "system" fn create_device(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    larp_gpu::resource::use_allocator(super::xmem::XMemAlloc, super::xmem::XMemFree);
    larp_gpu::on_failure(save_gpu_failure, host_gpu_failed);
    larp_gpu::on_window_gone(super::lifecycle::window_gone);
    device::create(adapter, parameters, iid, out)
}

/// The crash log gets a host GPU failure when it is found, and again with
/// each thing learned of it: the last record of a run counts.
fn save_gpu_failure(what: &str) {
    larp_loader::save_crash(&gpu_failure(what));
}

fn gpu_failure(what: &str) -> String {
    format!("larp: host GPU failure: {what}")
}

/// A host GPU failure, saved before, ends the run like a crash: printed,
/// then the process ends as the console ends a title.
fn host_gpu_failed(what: &str) -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    larp_core::logging::flush();
    larp_loader::print_crash(&gpu_failure(what));
    super::gameinput::shutdown();
    const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
    // SAFETY: ends our own process.
    unsafe { TerminateProcess(GetCurrentProcess(), DXGI_ERROR_DEVICE_REMOVED) };
    unreachable!("the process has ended")
}

/// Keeps the host's translations of the title's shaders in `dir` (a
/// folder of the cache) across runs, and its compiled pipelines beside it
/// (`pipelines`).
pub fn use_shader_cache(dir: std::path::PathBuf) {
    larp_gpu::pipeline::use_pipeline_cache(dir.with_file_name("pipelines"));
    larp_gpu::shader_cache::use_shader_cache(dir);
}

pub use larp_gpu::{card_wait_standing, notices_from};
pub use larp_gpu::pipeline::{save_pipeline_cache, stacks_at_stall, wait_until_all_made};
/// Offline shader cache warming helpers (`larp prepare-shaders`).
pub use larp_gpu::shader_cache::{
    prepare_host_for_cache, stats as shader_cache_stats, warm_container,
};
/// Our own compiled shaders in place of translations, for the run's start and the offline
/// translator.
pub use larp_gpu::shader_replace;

/// The title's watchdog heartbeat is at `at`: it is fed while the title's
/// threads wait for pipelines.
pub fn feed_watchdog_at(at: usize) {
    larp_gpu::pipeline::feed_watchdog_at(at);
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "d3d12x",
        dlls: &["d3d12_xs.dll"],
        exports: vec![
            HleExport {
                name: "D3D12ConfigureVirtualMemoryX",
                address: device::configure_virtual_memory as *const () as usize,
            },
            HleExport {
                name: "D3D12XboxCreateDevice",
                address: create_device as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeRootSignature",
                address: larp_gpu::root::serialize as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeVersionedRootSignature",
                address: larp_gpu::root::serialize_versioned as *const () as usize,
            },
            // The AMD upscaler's (Series S).
            HleExport {
                name: "D3D12CreateRootSignatureDeserializer",
                address: larp_gpu::root::create_deserializer as *const () as usize,
            },
            // A data import: the title reads the id at this address.
            HleExport {
                name: "IID_ID3D12Device",
                address: (&raw const device::IID) as usize,
            },
        ],
    }
}
