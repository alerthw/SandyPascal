//! An output as the engine is to see it: Windows' own, with another number of loudspeakers, and with its streams handed to [`crate::level`].
//!
//! The function that begins an output asks it for two things: how many channels Windows mixes for it, by which it chooses between two, 5.1 and 7.1,
//! and spatial sound, of which it opens its two streams. So the output is wrapped, and those two answers with it. Everything else goes through to
//! Windows. Nothing of ours is between the engine and a stream that plays, with one exception: on a 5.1 output whose surround loudspeakers stand
//! behind the listener, Windows is asked for those in the place of the ones at the sides, which such an output does not have.
//!
//! An output is only wrapped where one of these is wanted ([`around`]). `LARP_AUDIO_PROXY=0`: never. `LARP_AUDIO_51_REMAP=0`: a 5.1 output like that
//! gets the loudspeakers at the sides, as before.
//!
//! After COROQ 1.5.1 (rad:z4UZCHMaBaq3yLXwHoG1q5DXVQL5U, `coroq-hle/src/modules/media/audio_endpoint.rs`, GPL-3.0-or-later).
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::*};

use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, HANDLE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE, AudioObjectType, AudioObjectType_BackLeft, AudioObjectType_BackRight, AudioObjectType_SideLeft, AudioObjectType_SideRight,
    DEVICE_STATE, IAudioClient, IAudioClient_Vtbl, IMMDevice, IMMDevice_Vtbl, ISpatialAudioClient, ISpatialAudioClient_Vtbl,
    ISpatialAudioObjectRenderStream, ISpatialAudioObjectRenderStream_Vtbl, ISpatialAudioObjectRenderStreamBase, ISpatialAudioObjectRenderStreamBase_Vtbl,
    SpatialAudioObjectRenderStreamActivationParams, WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX, STGM};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PWSTR};

use crate::{choice, guard, level};

/// An object of ours in the place of one of Windows'.
#[repr(C)]
struct Proxy<T: Stands> {
    vtable: *const T::Vtable,
    refs: AtomicU32,
    own: T,
}

/// What stands in for an object of Windows'.
trait Stands: 'static {
    type Vtable;
    /// The interfaces it answers to itself; of others Windows' object answers.
    const OWN: &'static [GUID];
    fn table() -> &'static Self::Vtable;
    fn real(&self) -> &IUnknown;
}

/// Ours, as the engine holds it: a pointer that counts for one.
fn made<T: Stands>(own: T) -> *mut c_void {
    Box::into_raw(Box::new(Proxy { vtable: T::table(), refs: AtomicU32::new(1), own })).cast()
}

/// # Safety
/// `this` is one that [`made`] gave for `T`, and is held by the caller.
unsafe fn of<'a, T: Stands>(this: *mut c_void) -> &'a T {
    // SAFETY: by contract.
    unsafe { &(*this.cast::<Proxy<T>>()).own }
}

unsafe extern "system" fn query<T: Stands>(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's interface, name and place.
    unsafe {
        if *iid == IUnknown::IID || T::OWN.contains(&*iid) {
            add_ref::<T>(this);
            out.write(this);
            return S_OK;
        }
        out.write(std::ptr::null_mut());
        let answer = of::<T>(this).real().query(iid, out);
        if answer.is_err() { E_NOINTERFACE } else { answer }
    }
}

unsafe extern "system" fn add_ref<T: Stands>(this: *mut c_void) -> u32 {
    // SAFETY: the caller's interface.
    unsafe { (*this.cast::<Proxy<T>>()).refs.fetch_add(1, Relaxed) + 1 }
}

unsafe extern "system" fn release<T: Stands>(this: *mut c_void) -> u32 {
    // SAFETY: the caller's interface; whoever lets go of the last one is the last who knows it.
    unsafe {
        let left = (*this.cast::<Proxy<T>>()).refs.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(this.cast::<Proxy<T>>()));
        }
        left
    }
}

const fn base<T: Stands>() -> IUnknown_Vtbl {
    IUnknown_Vtbl { QueryInterface: query::<T>, AddRef: add_ref::<T>, Release: release::<T> }
}

/// Functions that go through to Windows' object as they are.
macro_rules! through {
    ($of:ty, $real:ty: $($name:ident($($arg:ident: $type:ty),*);)+) => {
        $(#[allow(non_snake_case)]
        unsafe extern "system" fn $name(this: *mut c_void $(, $arg: $type)*) -> HRESULT {
            // SAFETY: the caller's interface and arguments, for the same function of Windows'.
            unsafe {
                let real: &$real = &of::<$of>(this).real;
                (Interface::vtable(real).$name)(Interface::as_raw(real) $(, $arg)*)
            }
        })+
    };
}

// ---- The output ----------------------------------------------------------------------------------------------------------------------------

struct Device {
    real: IMMDevice,
    /// How many channels it is said to have, if not as many as it has.
    channels: Option<u16>,
    /// Its surround loudspeakers are behind the listener, and are to be asked for.
    behind: bool,
}

mod device {
    use super::*;

    through! { Device, IMMDevice:
        OpenPropertyStore(access: STGM, out: *mut *mut c_void);
        GetId(out: *mut PWSTR);
        GetState(out: *mut DEVICE_STATE);
    }

    unsafe extern "system" fn activate(this: *mut c_void, iid: *const GUID, context: CLSCTX, params: *const PROPVARIANT, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: the caller's interface and arguments; what Windows gave is held by the wrapper from then on.
        unsafe {
            let device = of::<Device>(this);
            let answer = (device.real.vtable().Activate)(device.real.as_raw(), iid, context, params, out);
            if answer.is_err() || iid.is_null() || out.is_null() || (*out).is_null() {
                return answer;
            }
            if let (IAudioClient::IID, Some(channels)) = (*iid, device.channels) {
                out.write(made(Client { real: IAudioClient::from_raw(*out), channels }));
            } else if *iid == ISpatialAudioClient::IID {
                out.write(made(Spatial { real: ISpatialAudioClient::from_raw(*out), behind: device.behind }));
            }
            answer
        }
    }

    pub static TABLE: IMMDevice_Vtbl = IMMDevice_Vtbl { base__: base::<Device>(), Activate: activate, OpenPropertyStore, GetId, GetState };
}

impl Stands for Device {
    type Vtable = IMMDevice_Vtbl;
    const OWN: &'static [GUID] = &[IMMDevice::IID];
    fn table() -> &'static IMMDevice_Vtbl {
        &device::TABLE
    }
    fn real(&self) -> &IUnknown {
        (&self.real).into()
    }
}

// ---- How many channels it has ----------------------------------------------------------------------------------------------------------------

struct Client {
    real: IAudioClient,
    channels: u16,
}

mod client {
    use super::*;

    through! { Client, IAudioClient:
        Initialize(mode: AUDCLNT_SHAREMODE, flags: u32, duration: i64, period: i64, format: *const WAVEFORMATEX, session: *const GUID);
        GetBufferSize(out: *mut u32);
        GetStreamLatency(out: *mut i64);
        GetCurrentPadding(out: *mut u32);
        IsFormatSupported(mode: AUDCLNT_SHAREMODE, format: *const WAVEFORMATEX, closest: *mut *mut WAVEFORMATEX);
        GetDevicePeriod(usual: *mut i64, least: *mut i64);
        Start();
        Stop();
        Reset();
        SetEventHandle(event: HANDLE);
        GetService(iid: *const GUID, out: *mut *mut c_void);
    }

    unsafe extern "system" fn mix_format(this: *mut c_void, out: *mut *mut WAVEFORMATEX) -> HRESULT {
        // SAFETY: the caller's interface and place; the format is a new one, the caller's from here on.
        unsafe {
            let client = of::<Client>(this);
            let answer = (client.real.vtable().GetMixFormat)(client.real.as_raw(), out);
            if answer.is_ok() && !out.is_null() && !(*out).is_null() {
                say_channels(&mut **out, client.channels);
            }
            answer
        }
    }

    pub static TABLE: IAudioClient_Vtbl = IAudioClient_Vtbl {
        base__: base::<Client>(),
        Initialize,
        GetBufferSize,
        GetStreamLatency,
        GetCurrentPadding,
        IsFormatSupported,
        GetMixFormat: mix_format,
        GetDevicePeriod,
        Start,
        Stop,
        Reset,
        SetEventHandle,
        GetService,
    };
}

impl Stands for Client {
    type Vtable = IAudioClient_Vtbl;
    const OWN: &'static [GUID] = &[IAudioClient::IID];
    fn table() -> &'static IAudioClient_Vtbl {
        &client::TABLE
    }
    fn real(&self) -> &IUnknown {
        (&self.real).into()
    }
}

/// The format with so many channels. (The engine reads no more of it than their number; the sizes go with that.)
fn say_channels(format: &mut WAVEFORMATEX, channels: u16) {
    let block = channels * (format.wBitsPerSample / 8);
    format.nChannels = channels;
    format.nBlockAlign = block;
    format.nAvgBytesPerSec = format.nSamplesPerSec * u32::from(block);
}

// ---- Its spatial sound -----------------------------------------------------------------------------------------------------------------------

struct Spatial {
    real: ISpatialAudioClient,
    behind: bool,
}

mod spatial {
    use super::*;

    through! { Spatial, ISpatialAudioClient:
        GetStaticObjectPosition(kind: AudioObjectType, x: *mut f32, y: *mut f32, z: *mut f32);
        GetNativeStaticObjectTypeMask(out: *mut AudioObjectType);
        GetMaxDynamicObjectCount(out: *mut u32);
        GetSupportedAudioObjectFormatEnumerator(out: *mut *mut c_void);
        GetMaxFrameCount(format: *const WAVEFORMATEX, out: *mut u32);
        IsAudioObjectFormatSupported(format: *const WAVEFORMATEX);
        IsSpatialAudioStreamAvailable(iid: *const GUID, params: *const PROPVARIANT);
    }

    unsafe extern "system" fn activate(this: *mut c_void, params: *const PROPVARIANT, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: the caller's interface and arguments; what Windows gave is held by the wrapper from then on, if there is one.
        unsafe {
            let spatial = of::<Spatial>(this);
            let ask = |params| (spatial.real.vtable().ActivateSpatialAudioStream)(spatial.real.as_raw(), params, iid, out);
            let stream = !iid.is_null() && *iid == ISpatialAudioObjectRenderStream::IID;
            let mut answer = None;
            let mut behind = false;
            if stream && spatial.behind {
                // (No stream without them is worse than one with loudspeakers the output does not have.)
                let asked = with_params(params, |mask| surround_behind(mask).ok_or(())).map(|params| ask(params.variant()));
                answer = asked.filter(|answer| answer.is_ok());
                behind = answer.is_some();
            }
            let answer = answer.unwrap_or_else(|| ask(params));
            if !stream || answer.is_err() || out.is_null() || (*out).is_null() {
                return answer;
            }
            if behind {
                once!(info, "sound: the surround loudspeakers of this 5.1 output are behind the listener and play what is at the sides (LARP_AUDIO_51_REMAP)");
            }
            guard((), || {
                if let Some(stream) = ISpatialAudioObjectRenderStream::from_raw_borrowed(&*out) {
                    level::made(stream);
                }
            });
            if behind {
                out.write(made(Stream { real: ISpatialAudioObjectRenderStream::from_raw(*out) }));
            }
            answer
        }
    }

    pub static TABLE: ISpatialAudioClient_Vtbl = ISpatialAudioClient_Vtbl {
        base__: base::<Spatial>(),
        GetStaticObjectPosition,
        GetNativeStaticObjectTypeMask,
        GetMaxDynamicObjectCount,
        GetSupportedAudioObjectFormatEnumerator,
        GetMaxFrameCount,
        IsAudioObjectFormatSupported,
        IsSpatialAudioStreamAvailable,
        ActivateSpatialAudioStream: activate,
    };
}

impl Stands for Spatial {
    type Vtable = ISpatialAudioClient_Vtbl;
    const OWN: &'static [GUID] = &[ISpatialAudioClient::IID];
    fn table() -> &'static ISpatialAudioClient_Vtbl {
        &spatial::TABLE
    }
    fn real(&self) -> &IUnknown {
        (&self.real).into()
    }
}

/// What a stream is asked for with, changed: Windows' own shape of it, whose parts point at each other.
struct Params {
    variant: ManuallyDrop<PROPVARIANT>,
    _params: Box<ManuallyDrop<SpatialAudioObjectRenderStreamActivationParams>>,
}

impl Params {
    fn variant(&self) -> *const PROPVARIANT {
        &raw const *self.variant
    }
}

/// The same parameters with another mask of loudspeakers; none if they are of another kind, or the mask stays.
///
/// # Safety
/// Null, or parameters for a stream that may be read.
unsafe fn with_params(params: *const PROPVARIANT, mask: impl FnOnce(i32) -> Result<i32, ()>) -> Option<Params> {
    // SAFETY: by contract; it is read as what it says it is. The copies are never given back: they hold what the caller's hold.
    unsafe {
        let mut variant = ManuallyDrop::new(params.as_ref().map(|params| std::ptr::read(params))?);
        let inner = &mut *variant.Anonymous.Anonymous;
        let blob = &mut inner.Anonymous.blob;
        const BYTES: usize = size_of::<SpatialAudioObjectRenderStreamActivationParams>();
        if inner.vt != VT_BLOB || blob.cbSize as usize != BYTES || blob.pBlobData.is_null() {
            return None;
        }
        let mut params = Box::new(ManuallyDrop::new(blob.pBlobData.cast::<SpatialAudioObjectRenderStreamActivationParams>().read_unaligned()));
        params.StaticObjectTypeMask = AudioObjectType(mask(params.StaticObjectTypeMask.0).ok()?);
        blob.pBlobData = (&raw mut **params).cast();
        Some(Params { variant, _params: params })
    }
}

const SIDES: i32 = AudioObjectType_SideLeft.0 | AudioObjectType_SideRight.0;
const BACKS: i32 = AudioObjectType_BackLeft.0 | AudioObjectType_BackRight.0;

/// The loudspeakers behind in the place of those at the sides; none if there is nothing to change.
fn surround_behind(mask: i32) -> Option<i32> {
    (mask & SIDES == SIDES && mask & BACKS == 0).then_some(mask & !SIDES | BACKS)
}

// ---- A stream whose surround loudspeakers have another name -----------------------------------------------------------------------------------

struct Stream {
    real: ISpatialAudioObjectRenderStream,
}

mod stream {
    use super::*;

    through! { Stream, ISpatialAudioObjectRenderStreamBase:
        GetAvailableDynamicObjectCount(out: *mut u32);
        GetService(iid: *const GUID, out: *mut *mut c_void);
        Start();
        Stop();
        Reset();
        BeginUpdatingAudioObjects(dynamic: *mut u32, frames: *mut u32);
        EndUpdatingAudioObjects();
    }

    unsafe extern "system" fn activate(this: *mut c_void, kind: AudioObjectType, out: *mut *mut c_void) -> HRESULT {
        let instead = [(AudioObjectType_SideLeft, AudioObjectType_BackLeft), (AudioObjectType_SideRight, AudioObjectType_BackRight)];
        let kind = instead.iter().find(|(side, _)| *side == kind).map_or(kind, |(_, back)| *back);
        // SAFETY: the caller's interface and place.
        unsafe {
            let real = &of::<Stream>(this).real;
            (real.vtable().ActivateSpatialAudioObject)(real.as_raw(), kind, out)
        }
    }

    pub static TABLE: ISpatialAudioObjectRenderStream_Vtbl = ISpatialAudioObjectRenderStream_Vtbl {
        base__: ISpatialAudioObjectRenderStreamBase_Vtbl {
            base__: base::<Stream>(),
            GetAvailableDynamicObjectCount,
            GetService,
            Start,
            Stop,
            Reset,
            BeginUpdatingAudioObjects,
            EndUpdatingAudioObjects,
        },
        ActivateSpatialAudioObject: activate,
    };
}

impl Stands for Stream {
    type Vtable = ISpatialAudioObjectRenderStream_Vtbl;
    const OWN: &'static [GUID] = &[ISpatialAudioObjectRenderStream::IID, ISpatialAudioObjectRenderStreamBase::IID];
    fn table() -> &'static ISpatialAudioObjectRenderStream_Vtbl {
        &stream::TABLE
    }
    fn real(&self) -> &IUnknown {
        (&self.real).into()
    }
}

// ---- When ------------------------------------------------------------------------------------------------------------------------------------

/// Not `off`, by its variable.
fn not_off(value: Option<&str>) -> bool {
    !value.is_some_and(|value| ["0", "off", "false", "no"].iter().any(|no| value.trim().eq_ignore_ascii_case(no)))
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| not_off(std::env::var("LARP_AUDIO_PROXY").ok().as_deref()))
}

/// Whether the output is a 5.1 one whose surround loudspeakers are behind, and those are to be asked for.
fn behind(output: &IMMDevice) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| not_off(std::env::var("LARP_AUDIO_51_REMAP").ok().as_deref())) && crate::endpoint::mask_of(output) == Some(FIVE_ONE_BEHIND)
}

/// `KSAUDIO_SPEAKER_5POINT1`: front, center, low and back.
const FIVE_ONE_BEHIND: u32 = 0x3F;

/// The output as the engine is to see it; none: as it is, for nothing was chosen that would change it.
pub fn around(output: &IMMDevice) -> Option<IMMDevice> {
    if !on() {
        return None;
    }
    let (channels, behind) = (choice::speakers().channels(), behind(output));
    (channels.is_some() || behind || level::matters()).then(|| wrap(output, channels, behind))
}

fn wrap(output: &IMMDevice, channels: Option<u16>, behind: bool) -> IMMDevice {
    // SAFETY: a new object with that interface, whose one count goes over.
    unsafe { IMMDevice::from_raw(made(Device { real: output.clone(), channels, behind })) }
}

#[cfg(test)]
pub mod tests {
    use windows::Win32::Media::Audio::{AudioCategory_GameEffects, IAudioStreamVolume, WAVE_FORMAT_PCM};
    use windows::Win32::System::Com::{BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::System::Threading::CreateEventW;

    use super::*;

    /// The parameters of a stream for these loudspeakers, as the engine puts them together.
    fn with<T>(format: *const WAVEFORMATEX, mask: i32, event: HANDLE, use_it: impl FnOnce(*const PROPVARIANT) -> T) -> T {
        let params = ManuallyDrop::new(SpatialAudioObjectRenderStreamActivationParams {
            ObjectFormat: format,
            StaticObjectTypeMask: AudioObjectType(mask),
            Category: AudioCategory_GameEffects,
            EventHandle: event,
            ..Default::default()
        });
        let mut variant = ManuallyDrop::new(PROPVARIANT::default());
        // SAFETY: a value that says what it is.
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = VT_BLOB;
            inner.Anonymous.blob = BLOB { cbSize: size_of_val(&params) as u32, pBlobData: (&raw const params).cast_mut().cast() };
        }
        use_it(&raw const *variant)
    }

    #[test]
    fn surround_loudspeakers_go_from_the_sides_to_the_back_and_nothing_else_does() {
        // Front, center and low with the sides: a 5.1 mix.
        let sides = 0x1E | SIDES;
        assert_eq!(surround_behind(sides), Some(0x1E | BACKS));
        assert_eq!([0x6, 0x1E, sides | BACKS, 0x1E | BACKS, 0x1E | AudioObjectType_SideLeft.0].map(surround_behind), [None; 5]);
        let format = WAVEFORMATEX::default();
        with(&format, sides, HANDLE(7 as _), |params| {
            // SAFETY: parameters of a stream.
            let changed = unsafe { with_params(params, |mask| surround_behind(mask).ok_or(())) }.unwrap();
            let of = |params: *const PROPVARIANT| {
                // SAFETY: as above.
                let params = unsafe { (&(*params).Anonymous.Anonymous).Anonymous.blob.pBlobData.cast::<SpatialAudioObjectRenderStreamActivationParams>().read_unaligned() };
                let (format, mask, event, category) = (params.ObjectFormat, params.StaticObjectTypeMask.0, params.EventHandle, params.Category);
                (format, mask, event, category)
            };
            assert_eq!(of(changed.variant()), (&raw const format, 0x1E | BACKS, HANDLE(7 as _), AudioCategory_GameEffects));
            assert_eq!(of(params).1, sides, "the engine's own stay as they are");
        });
        // SAFETY: none, or nothing of the kind.
        unsafe {
            assert!(with_params(std::ptr::null(), Ok).is_none());
            assert!(with_params(&PROPVARIANT::default(), Ok).is_none());
        }
        with(&format, 0x6, HANDLE::default(), |params| {
            // SAFETY: parameters of a stream.
            assert!(unsafe { with_params(params, |mask| surround_behind(mask).ok_or(())) }.is_none());
        });
    }

    #[test]
    fn a_format_says_as_many_channels_as_are_chosen() {
        let mut format =
            WAVEFORMATEX { wFormatTag: WAVE_FORMAT_PCM as u16, nChannels: 2, nSamplesPerSec: 48_000, nAvgBytesPerSec: 384_000, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };
        say_channels(&mut format, 8);
        let (channels, block, bytes) = (format.nChannels, format.nBlockAlign, format.nAvgBytesPerSec);
        assert_eq!((channels, block, bytes), (8, 32, 1_536_000));
    }

    #[test]
    fn a_switch_is_off_only_if_it_says_so() {
        assert!([None, Some(""), Some("1"), Some("on")].iter().all(|value| not_off(*value)));
        assert!(["0", " off ", "FALSE", "no"].iter().all(|value| !not_off(Some(value))));
    }

    /// The volume of a stream is that of its loudspeakers, by the meter Windows has at the output. (A low tone, a second and a half on the first output
    /// that plays.)
    #[test]
    #[ignore = "plays on one of this PC's outputs"]
    fn a_stream_with_less_volume_is_as_much_quieter() {
        use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
        use windows::Win32::System::Threading::WaitForSingleObject;
        const LOUD: f32 = 0.01;
        // SAFETY: Windows' interfaces, used as the engine uses them.
        let peaks = |output: &IMMDevice| unsafe {
            let meter: IAudioMeterInformation = output.Activate(CLSCTX_ALL, None)?;
            let spatial: ISpatialAudioClient = wrap(output, None, false).Activate(CLSCTX_ALL, None)?;
            let formats = spatial.GetSupportedAudioObjectFormatEnumerator()?;
            let event = CreateEventW(None, false, false, None)?;
            let stream: ISpatialAudioObjectRenderStream = with(formats.GetFormat(0)?, 0x6, event, |params| spatial.ActivateSpatialAudioStream(params))?;
            let volume: IAudioStreamVolume = stream.GetService()?;
            stream.Start()?;
            let sides = [stream.ActivateSpatialAudioObject(AudioObjectType(2))?, stream.ActivateSpatialAudioObject(AudioObjectType(4))?];
            let (mut at, mut peaks) = (0u32, Vec::new());
            for to in [1.0, 0.5, 0.0] {
                volume.SetAllVolumes(&[to])?;
                let mut most = 0f32;
                for period in 0..50 {
                    WaitForSingleObject(event, 100);
                    let (mut dynamic, mut frames) = (0, 0);
                    stream.BeginUpdatingAudioObjects(&mut dynamic, &mut frames)?;
                    for side in &sides {
                        let (mut samples, mut bytes) = (std::ptr::null_mut(), 0);
                        side.GetBuffer(&mut samples, &mut bytes)?;
                        for n in 0..bytes / 4 {
                            samples.cast::<f32>().add(n as usize).write(((at + n) as f32 * 0.05).sin() * LOUD);
                        }
                    }
                    at += frames;
                    stream.EndUpdatingAudioObjects()?;
                    if period > 25 {
                        most = most.max(meter.GetPeakValue()?);
                    }
                }
                peaks.push(most);
            }
            windows::core::Result::Ok(peaks)
        };
        // SAFETY: this thread has not used COM yet.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.unwrap();
        let outputs = crate::endpoint::outputs().unwrap();
        let peaks = outputs.iter().filter_map(|output| peaks(output).inspect_err(|e| println!("{e}")).ok()).find(|peaks| peaks[0] > LOUD / 4.0);
        println!("whole, half and none: {peaks:?}");
        let peaks = peaks.expect("an output that plays");
        assert!((peaks[1] / peaks[0] - 0.5).abs() < 0.1 && peaks[2] < LOUD / 100.0);
    }

    /// Everything the engine asks of an output, of each of this PC's, as it is and wrapped. (Nothing is heard of it.)
    #[test]
    #[ignore = "asks this PC's outputs"]
    fn a_wrapped_output_answers_as_the_engine_wants_it() {
        // SAFETY: Windows' interfaces, used as the engine uses them.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).unwrap();
            for device in crate::endpoint::outputs().unwrap() {
                let Ok(plain) = device.Activate::<ISpatialAudioClient>(CLSCTX_ALL, None) else { continue };
                for (channels, behind) in [(None, false), (Some(2), false), (Some(6), true), (Some(8), false)] {
                    let wrapped = wrap(&device, channels, behind);
                    let same: IMMDevice = wrapped.cast().unwrap();
                    assert_eq!(same.as_raw(), wrapped.as_raw());
                    assert_eq!(same.GetState().unwrap(), device.GetState().unwrap());
                    assert!(wrapped.cast::<IAudioClient>().is_err());
                    let client: IAudioClient = wrapped.Activate(CLSCTX_ALL, None).unwrap();
                    let format = client.GetMixFormat().unwrap();
                    let said = (*format).nChannels;
                    CoTaskMemFree(Some(format.cast()));
                    assert_eq!(said, channels.unwrap_or_else(|| crate::endpoint::see(&device).channels.unwrap()));
                    let spatial: ISpatialAudioClient = wrapped.Activate(CLSCTX_ALL, None).unwrap();
                    let formats = spatial.GetSupportedAudioObjectFormatEnumerator().unwrap();
                    let format = formats.GetFormat(0).unwrap();
                    spatial.IsAudioObjectFormatSupported(format).unwrap();
                    assert_eq!(spatial.GetMaxDynamicObjectCount().unwrap(), plain.GetMaxDynamicObjectCount().unwrap());
                    let event = CreateEventW(None, false, false, None).unwrap();
                    level::over(true);
                    let stream: ISpatialAudioObjectRenderStream = with(format, 0x1E | SIDES, event, |params| spatial.ActivateSpatialAudioStream(params)).unwrap();
                    stream.Start().unwrap();
                    let left = stream.ActivateSpatialAudioObject(AudioObjectType_SideLeft).unwrap();
                    let kind = left.GetAudioObjectType().unwrap();
                    assert_eq!(kind, if behind { AudioObjectType_BackLeft } else { AudioObjectType_SideLeft });
                    let (mut dynamic, mut frames) = (0, 0);
                    stream.BeginUpdatingAudioObjects(&mut dynamic, &mut frames).unwrap();
                    stream.EndUpdatingAudioObjects().unwrap();
                    let volume: IAudioStreamVolume = stream.GetService().unwrap();
                    let count = volume.GetChannelCount().unwrap();
                    volume.SetAllVolumes(&vec![0.25; count as usize]).unwrap();
                    assert_eq!(volume.GetChannelVolume(0).unwrap(), 0.25);
                    println!("{:?} behind {behind}: {said} channels, {frames} frames, a volume of {count}", channels);
                    stream.Stop().unwrap();
                    level::over(false);
                    drop((left, volume, stream));
                    // (Some drivers take a moment to give an output back.)
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
            }
        }
    }
}
