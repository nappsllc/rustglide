//! The COM objects Frame Server uses: class factory → activator
//! (IMFActivate) → media source (IMFMediaSourceEx, IMFGetService,
//! IKsControl) with one video stream (IMFMediaStream2, IKsControl).

use crate::{shm, CLSID, FPS, HEIGHT, WIDTH};
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows_core::{implement, IUnknown, Interface, Ref, BOOL, GUID, HRESULT, PCWSTR, PWSTR};

/// Live objects + server locks (DllCanUnloadNow).
static LIVE: AtomicIsize = AtomicIsize::new(0);
/// This DLL's module handle (for its path when registering).
static MODULE: AtomicIsize = AtomicIsize::new(0);

const MF_E_SHUTDOWN_: HRESULT = MF_E_SHUTDOWN;
/// HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND): "no such KS property".
const E_SET_NOT_FOUND: HRESULT = HRESULT(0x80070492u32 as i32);

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

// --- class factory ------------------------------------------------------------

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> windows_core::Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let act: IMFActivate = Activator::new()?.into();
        unsafe { act.query(riid, ppv).ok() }
    }
    fn LockServer(&self, lock: BOOL) -> windows_core::Result<()> {
        LIVE.fetch_add(if lock.as_bool() { 1 } else { -1 }, Ordering::SeqCst);
        Ok(())
    }
}

// --- activator ----------------------------------------------------------------

/// IMFActivate over an attribute store; `ActivateObject` makes the source.
#[implement(IMFActivate)]
struct Activator {
    attrs: IMFAttributes,
    source: Mutex<Option<IMFMediaSource>>,
}

impl Activator {
    fn new() -> windows_core::Result<Activator> {
        let mut a = None;
        unsafe { MFCreateAttributes(&mut a, 4)? };
        let attrs = a.ok_or(windows_core::Error::from(E_FAIL))?;
        LIVE.fetch_add(1, Ordering::SeqCst);
        Ok(Activator { attrs, source: Mutex::new(None) })
    }
}

impl Drop for Activator {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

impl IMFActivate_Impl for Activator_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> windows_core::Result<()> {
        let mut slot = self.source.lock().map_err(|_| windows_core::Error::from(E_FAIL))?;
        if slot.is_none() {
            let src: IMFMediaSource = Source::new(&self.attrs)?;
            *slot = Some(src);
        }
        match slot.as_ref() {
            Some(s) => unsafe { s.query(riid, ppv).ok() },
            None => Err(E_FAIL.into()),
        }
    }
    fn ShutdownObject(&self) -> windows_core::Result<()> {
        if let Ok(mut s) = self.source.lock()
            && let Some(src) = s.take()
        {
            let _ = unsafe { src.Shutdown() };
        }
        Ok(())
    }
    fn DetachObject(&self) -> windows_core::Result<()> {
        if let Ok(mut s) = self.source.lock() {
            *s = None;
        }
        Ok(())
    }
}

/// IMFAttributes, passed through to `self.attrs`.
macro_rules! delegate_attributes {
    ($t:ty, $f:ident) => {
        impl IMFAttributes_Impl for $t {
            fn GetItem(&self, k: *const GUID, v: *mut PROPVARIANT) -> windows_core::Result<()> { unsafe { self.$f.GetItem(k, Some(v)) } }
            fn GetItemType(&self, k: *const GUID) -> windows_core::Result<MF_ATTRIBUTE_TYPE> { unsafe { self.$f.GetItemType(k) } }
            fn CompareItem(&self, k: *const GUID, v: *const PROPVARIANT) -> windows_core::Result<BOOL> { unsafe { self.$f.CompareItem(k, v) } }
            fn Compare(&self, t: Ref<IMFAttributes>, m: MF_ATTRIBUTES_MATCH_TYPE) -> windows_core::Result<BOOL> { unsafe { self.$f.Compare(t.as_ref(), m) } }
            fn GetUINT32(&self, k: *const GUID) -> windows_core::Result<u32> { unsafe { self.$f.GetUINT32(k) } }
            fn GetUINT64(&self, k: *const GUID) -> windows_core::Result<u64> { unsafe { self.$f.GetUINT64(k) } }
            fn GetDouble(&self, k: *const GUID) -> windows_core::Result<f64> { unsafe { self.$f.GetDouble(k) } }
            fn GetGUID(&self, k: *const GUID) -> windows_core::Result<GUID> { unsafe { self.$f.GetGUID(k) } }
            fn GetStringLength(&self, k: *const GUID) -> windows_core::Result<u32> { unsafe { self.$f.GetStringLength(k) } }
            fn GetString(&self, k: *const GUID, buf: PWSTR, n: u32, len: *mut u32) -> windows_core::Result<()> {
                unsafe { self.$f.GetString(k, core::slice::from_raw_parts_mut(buf.0, n as usize), Some(len)) }
            }
            fn GetAllocatedString(&self, k: *const GUID, v: *mut PWSTR, len: *mut u32) -> windows_core::Result<()> { unsafe { self.$f.GetAllocatedString(k, v, len) } }
            fn GetBlobSize(&self, k: *const GUID) -> windows_core::Result<u32> { unsafe { self.$f.GetBlobSize(k) } }
            fn GetBlob(&self, k: *const GUID, buf: *mut u8, n: u32, len: *mut u32) -> windows_core::Result<()> {
                unsafe { self.$f.GetBlob(k, core::slice::from_raw_parts_mut(buf, n as usize), Some(len)) }
            }
            fn GetAllocatedBlob(&self, k: *const GUID, buf: *mut *mut u8, len: *mut u32) -> windows_core::Result<()> { unsafe { self.$f.GetAllocatedBlob(k, buf, len) } }
            fn GetUnknown(&self, k: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> windows_core::Result<()> {
                let u: IUnknown = unsafe { self.$f.GetUnknown(k)? };
                unsafe { u.query(riid, ppv).ok() }
            }
            fn SetItem(&self, k: *const GUID, v: *const PROPVARIANT) -> windows_core::Result<()> { unsafe { self.$f.SetItem(k, v) } }
            fn DeleteItem(&self, k: *const GUID) -> windows_core::Result<()> { unsafe { self.$f.DeleteItem(k) } }
            fn DeleteAllItems(&self) -> windows_core::Result<()> { unsafe { self.$f.DeleteAllItems() } }
            fn SetUINT32(&self, k: *const GUID, v: u32) -> windows_core::Result<()> { unsafe { self.$f.SetUINT32(k, v) } }
            fn SetUINT64(&self, k: *const GUID, v: u64) -> windows_core::Result<()> { unsafe { self.$f.SetUINT64(k, v) } }
            fn SetDouble(&self, k: *const GUID, v: f64) -> windows_core::Result<()> { unsafe { self.$f.SetDouble(k, v) } }
            fn SetGUID(&self, k: *const GUID, v: *const GUID) -> windows_core::Result<()> { unsafe { self.$f.SetGUID(k, v) } }
            fn SetString(&self, k: *const GUID, v: &PCWSTR) -> windows_core::Result<()> { unsafe { self.$f.SetString(k, *v) } }
            fn SetBlob(&self, k: *const GUID, buf: *const u8, n: u32) -> windows_core::Result<()> {
                unsafe { self.$f.SetBlob(k, core::slice::from_raw_parts(buf, n as usize)) }
            }
            fn SetUnknown(&self, k: *const GUID, u: Ref<IUnknown>) -> windows_core::Result<()> { unsafe { self.$f.SetUnknown(k, u.as_ref()) } }
            fn LockStore(&self) -> windows_core::Result<()> { unsafe { self.$f.LockStore() } }
            fn UnlockStore(&self) -> windows_core::Result<()> { unsafe { self.$f.UnlockStore() } }
            fn GetCount(&self) -> windows_core::Result<u32> { unsafe { self.$f.GetCount() } }
            fn GetItemByIndex(&self, i: u32, k: *mut GUID, v: *mut PROPVARIANT) -> windows_core::Result<()> { unsafe { self.$f.GetItemByIndex(i, k, Some(v)) } }
            fn CopyAllItems(&self, d: Ref<IMFAttributes>) -> windows_core::Result<()> { unsafe { self.$f.CopyAllItems(d.as_ref()) } }
        }
    };
}
delegate_attributes!(Activator_Impl, attrs);

// --- media source -------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum State {
    Stopped,
    Started,
    Shutdown,
}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl)]
struct Source {
    queue: IMFMediaEventQueue,
    attrs: IMFAttributes,
    pd: IMFPresentationDescriptor,
    stream: Mutex<Option<windows_core::ComObject<Stream>>>,
    state: Mutex<State>,
    started_once: Mutex<bool>,
}

fn media_type() -> windows_core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, ((WIDTH as u64) << 32) | HEIGHT as u64)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, ((FPS as u64) << 32) | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        t.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, WIDTH)?;
        t.SetUINT32(&MF_MT_SAMPLE_SIZE, shm::FRAME as u32)?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, (shm::FRAME as u32).saturating_mul(8 * FPS))?;
        Ok(t)
    }
}

impl Source {
    fn new(parent: &IMFAttributes) -> windows_core::Result<IMFMediaSource> {
        unsafe {
            let queue = MFCreateEventQueue()?;
            let mut a = None;
            MFCreateAttributes(&mut a, 4)?;
            let attrs = a.ok_or(windows_core::Error::from(E_FAIL))?;
            // The activator's attributes (Frame Server sets a few) travel along.
            let _ = parent.CopyAllItems(&attrs);
            let mt = media_type()?;
            let sd = MFCreateStreamDescriptor(0, &[Some(mt.clone())])?;
            sd.GetMediaTypeHandler()?.SetCurrentMediaType(&mt)?;
            sd.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
            sd.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
            sd.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
            sd.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)?;
            let pd = MFCreatePresentationDescriptor(Some(&[Some(sd.clone())]))?;
            pd.SelectStream(0)?;
            LIVE.fetch_add(1, Ordering::SeqCst);
            let obj = windows_core::ComObject::new(Source {
                queue,
                attrs,
                pd,
                stream: Mutex::new(None),
                state: Mutex::new(State::Stopped),
                started_once: Mutex::new(false),
            });
            let ex: IMFMediaSourceEx = obj.to_interface();
            let me: IMFMediaSource = ex.cast()?;
            let stream = Stream::new(me.clone(), sd)?;
            if let Ok(mut s) = obj.stream.lock() {
                *s = Some(stream);
            }
            Ok(me)
        }
    }

    fn live(&self) -> windows_core::Result<()> {
        match self.state.lock().map(|s| *s) {
            Ok(State::Shutdown) | Err(_) => Err(MF_E_SHUTDOWN_.into()),
            _ => Ok(()),
        }
    }

    fn stream(&self) -> windows_core::Result<IMFMediaStream2> {
        self.stream.lock().ok().and_then(|s| s.as_ref().map(|o| o.to_interface())).ok_or(windows_core::Error::from(MF_E_SHUTDOWN_))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

impl IMFMediaEventGenerator_Impl for Source_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> windows_core::Result<IMFMediaEvent> {
        self.live()?;
        unsafe { self.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> windows_core::Result<()> {
        self.live()?;
        unsafe { self.queue.BeginGetEvent(cb.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, r: Ref<IMFAsyncResult>) -> windows_core::Result<IMFMediaEvent> {
        self.live()?;
        unsafe { self.queue.EndGetEvent(r.as_ref()) }
    }
    fn QueueEvent(&self, met: u32, ext: *const GUID, hr: HRESULT, v: *const PROPVARIANT) -> windows_core::Result<()> {
        self.live()?;
        unsafe { self.queue.QueueEventParamVar(met, ext, hr, v) }
    }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> windows_core::Result<u32> {
        self.live()?;
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }
    fn CreatePresentationDescriptor(&self) -> windows_core::Result<IMFPresentationDescriptor> {
        self.live()?;
        unsafe { self.pd.Clone() }
    }
    fn Start(&self, pd: Ref<IMFPresentationDescriptor>, _fmt: *const GUID, pos: *const PROPVARIANT) -> windows_core::Result<()> {
        self.live()?;
        if pd.is_none() {
            return Err(E_INVALIDARG.into());
        }
        let stream = self.stream()?;
        unsafe {
            let first = match self.started_once.lock() {
                Ok(mut f) => !std::mem::replace(&mut *f, true),
                Err(_) => true,
            };
            let met = if first { MENewStream } else { MEUpdatedStream };
            self.queue.QueueEventParamUnk(met.0 as u32, &GUID::zeroed(), S_OK, &stream)?;
            stream.SetStreamState(MF_STREAM_STATE_RUNNING)?;
            if let Ok(mut s) = self.state.lock() {
                *s = State::Started;
            }
            self.queue.QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, pos)?;
        }
        Ok(())
    }
    fn Stop(&self) -> windows_core::Result<()> {
        self.live()?;
        if let Ok(s) = self.stream() {
            let _ = unsafe { s.SetStreamState(MF_STREAM_STATE_STOPPED) };
        }
        if let Ok(mut s) = self.state.lock() {
            *s = State::Stopped;
        }
        unsafe { self.queue.QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), S_OK, core::ptr::null()) }
    }
    fn Pause(&self) -> windows_core::Result<()> {
        // A live camera does not pause.
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }
    fn Shutdown(&self) -> windows_core::Result<()> {
        if let Ok(mut s) = self.state.lock() {
            *s = State::Shutdown;
        }
        if let Ok(mut s) = self.stream.lock()
            && let Some(st) = s.take()
        {
            // Ends the stream's queue and drops its link back to us.
            st.shutdown();
        }
        let _ = unsafe { self.queue.Shutdown() };
        Ok(())
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> windows_core::Result<IMFAttributes> {
        self.live()?;
        Ok(self.attrs.clone())
    }
    fn GetStreamAttributes(&self, id: u32) -> windows_core::Result<IMFAttributes> {
        self.live()?;
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        let s = self.stream()?;
        unsafe { s.GetStreamDescriptor()?.cast() }
    }
    fn SetD3DManager(&self, _m: Ref<IUnknown>) -> windows_core::Result<()> {
        // Frames are made in system memory.
        self.live()
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _s: *const GUID, _r: *const GUID, ppv: *mut *mut core::ffi::c_void) -> windows_core::Result<()> {
        if !ppv.is_null() {
            unsafe { *ppv = core::ptr::null_mut() };
        }
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

impl IKsControl_Impl for Source_Impl {
    fn KsProperty(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, ret: *mut u32) -> windows_core::Result<()> {
        no_ks(ret)
    }
    fn KsMethod(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, ret: *mut u32) -> windows_core::Result<()> {
        no_ks(ret)
    }
    fn KsEvent(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, ret: *mut u32) -> windows_core::Result<()> {
        no_ks(ret)
    }
}

fn no_ks(ret: *mut u32) -> windows_core::Result<()> {
    if !ret.is_null() {
        unsafe { *ret = 0 };
    }
    Err(E_SET_NOT_FOUND.into())
}

// --- the stream ---------------------------------------------------------------

#[implement(IMFMediaStream2, IKsControl)]
struct Stream {
    queue: IMFMediaEventQueue,
    sd: IMFStreamDescriptor,
    source: Mutex<Option<IMFMediaSource>>,
    state: AtomicU32,
    /// Shared memory with the app (opened or created lazily).
    shm: Mutex<Option<Mapping>>,
    frame: Mutex<Vec<u8>>,
}

const ST_STOPPED: u32 = 0;
const ST_RUNNING: u32 = 1;
const ST_SHUTDOWN: u32 = 3;

impl Stream {
    fn new(source: IMFMediaSource, sd: IMFStreamDescriptor) -> windows_core::Result<windows_core::ComObject<Stream>> {
        let queue = unsafe { MFCreateEventQueue()? };
        LIVE.fetch_add(1, Ordering::SeqCst);
        let s = Stream {
            queue,
            sd,
            source: Mutex::new(Some(source)),
            state: AtomicU32::new(ST_STOPPED),
            shm: Mutex::new(None),
            frame: Mutex::new(vec![0u8; shm::FRAME]),
        };
        Ok(windows_core::ComObject::new(s))
    }

    /// The source shut down: close the queue, drop the link back to it.
    fn shutdown(&self) {
        self.state.store(ST_SHUTDOWN, Ordering::SeqCst);
        if let Ok(mut s) = self.source.lock() {
            *s = None;
        }
        let _ = unsafe { self.queue.Shutdown() };
    }

    fn live(&self) -> windows_core::Result<()> {
        if self.state.load(Ordering::SeqCst) == ST_SHUTDOWN { Err(MF_E_SHUTDOWN_.into()) } else { Ok(()) }
    }

    /// The next frame: the app's, or the test pattern.
    fn next_sample(&self) -> windows_core::Result<IMFSample> {
        let now = now_ms();
        let mut frame = self.frame.lock().map_err(|_| windows_core::Error::from(E_FAIL))?;
        let mut got = false;
        if let Ok(mut m) = self.shm.lock() {
            if m.is_none() {
                *m = Mapping::create();
            }
            if let Some(map) = m.as_ref() {
                got = unsafe { shm::read(map.base, &mut frame, now) };
            }
        }
        if !got {
            shm::pattern(&mut frame, now);
        }
        unsafe {
            let buf = MFCreateMemoryBuffer(shm::FRAME as u32)?;
            let mut p = core::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            core::ptr::copy_nonoverlapping(frame.as_ptr(), p, shm::FRAME);
            buf.Unlock()?;
            buf.SetCurrentLength(shm::FRAME as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(MFGetSystemTime())?;
            sample.SetSampleDuration(10_000_000 / FPS as i64)?;
            Ok(sample)
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

impl IMFMediaEventGenerator_Impl for Stream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> windows_core::Result<IMFMediaEvent> {
        self.live()?;
        unsafe { self.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> windows_core::Result<()> {
        self.live()?;
        unsafe { self.queue.BeginGetEvent(cb.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, r: Ref<IMFAsyncResult>) -> windows_core::Result<IMFMediaEvent> {
        self.live()?;
        unsafe { self.queue.EndGetEvent(r.as_ref()) }
    }
    fn QueueEvent(&self, met: u32, ext: *const GUID, hr: HRESULT, v: *const PROPVARIANT) -> windows_core::Result<()> {
        self.live()?;
        unsafe { self.queue.QueueEventParamVar(met, ext, hr, v) }
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> windows_core::Result<IMFMediaSource> {
        self.live()?;
        self.source.lock().ok().and_then(|s| s.clone()).ok_or(windows_core::Error::from(MF_E_SHUTDOWN_))
    }
    fn GetStreamDescriptor(&self) -> windows_core::Result<IMFStreamDescriptor> {
        self.live()?;
        Ok(self.sd.clone())
    }
    fn RequestSample(&self, token: Ref<IUnknown>) -> windows_core::Result<()> {
        self.live()?;
        if self.state.load(Ordering::SeqCst) != ST_RUNNING {
            return Err(MF_E_INVALIDREQUEST.into());
        }
        let sample = self.next_sample()?;
        unsafe {
            if let Some(t) = token.as_ref() {
                sample.SetUnknown(&MFSampleExtension_Token, t)?;
            }
            self.queue.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample)
        }
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> windows_core::Result<()> {
        self.live()?;
        let (st, met) = if value == MF_STREAM_STATE_RUNNING { (ST_RUNNING, MEStreamStarted) } else { (ST_STOPPED, MEStreamStopped) };
        let was = self.state.swap(st, Ordering::SeqCst);
        if was != st {
            unsafe { self.queue.QueueEventParamVar(met.0 as u32, &GUID::zeroed(), S_OK, core::ptr::null())? };
        }
        Ok(())
    }
    fn GetStreamState(&self) -> windows_core::Result<MF_STREAM_STATE> {
        self.live()?;
        Ok(if self.state.load(Ordering::SeqCst) == ST_RUNNING { MF_STREAM_STATE_RUNNING } else { MF_STREAM_STATE_STOPPED })
    }
}

impl IKsControl_Impl for Stream_Impl {
    fn KsProperty(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, ret: *mut u32) -> windows_core::Result<()> {
        no_ks(ret)
    }
    fn KsMethod(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, ret: *mut u32) -> windows_core::Result<()> {
        no_ks(ret)
    }
    fn KsEvent(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, ret: *mut u32) -> windows_core::Result<()> {
        no_ks(ret)
    }
}

// --- shared memory ------------------------------------------------------------

/// The frame section, mapped. Created by Frame Server (it may create
/// Global objects); opened by the app (see `open`).
pub struct Mapping {
    handle: HANDLE,
    pub base: *mut u8,
}

unsafe impl Send for Mapping {}

impl Mapping {
    /// Create (or open) the section with access for everyone on this
    /// machine: the app runs as the user, Frame Server as Local Service.
    pub fn create() -> Option<Mapping> {
        use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
        use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
        use windows::Win32::System::Memory::*;
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            let sddl: Vec<u16> = "D:(A;;GA;;;WD)(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;BA)S:(ML;;NW;;;LW)".encode_utf16().chain(Some(0)).collect();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None).ok()?;
            let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
            let name: Vec<u16> = shm::NAME.encode_utf16().chain(Some(0)).collect();
            let h = CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&sa), PAGE_READWRITE, 0, shm::SIZE as u32, PCWSTR(name.as_ptr()));
            let _ = windows::Win32::Foundation::LocalFree(Some(HLOCAL(sd.0)));
            let h = h.ok()?;
            Self::map(h)
        }
    }

    /// Open the section Frame Server made (the app's side).
    pub fn open() -> Option<Mapping> {
        use windows::Win32::System::Memory::*;
        unsafe {
            let name: Vec<u16> = shm::NAME.encode_utf16().chain(Some(0)).collect();
            let h = OpenFileMappingW(FILE_MAP_WRITE.0 | FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())).ok()?;
            Self::map(h)
        }
    }

    unsafe fn map(h: HANDLE) -> Option<Mapping> {
        use windows::Win32::System::Memory::*;
        unsafe {
            let v = MapViewOfFile(h, FILE_MAP_WRITE | FILE_MAP_READ, 0, 0, shm::SIZE);
            if v.Value.is_null() {
                let _ = CloseHandle(h);
                return None;
            }
            Some(Mapping { handle: h, base: v.Value as *mut u8 })
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        use windows::Win32::System::Memory::*;
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.base as *mut _ });
            let _ = CloseHandle(self.handle);
        }
    }
}

// --- DLL exports --------------------------------------------------------------

pub mod exports {
    use super::*;
    use windows::Win32::System::Registry::*;

    pub use super::Mapping;

    #[unsafe(no_mangle)]
    extern "system" fn DllMain(module: HINSTANCE, reason: u32, _: *mut core::ffi::c_void) -> BOOL {
        if reason == 1 {
            MODULE.store(module.0 as isize, Ordering::SeqCst);
        }
        true.into()
    }

    #[unsafe(no_mangle)]
    extern "system" fn DllGetClassObject(clsid: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> HRESULT {
        if ppv.is_null() || clsid.is_null() {
            return E_POINTER;
        }
        unsafe { *ppv = core::ptr::null_mut() };
        if unsafe { *clsid } != CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let f: IClassFactory = Factory.into();
        unsafe { f.query(riid, ppv) }
    }

    #[unsafe(no_mangle)]
    extern "system" fn DllCanUnloadNow() -> HRESULT {
        if LIVE.load(Ordering::SeqCst) <= 0 { S_OK } else { S_FALSE }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn set_value(key: HKEY, name: Option<&str>, value: &str) -> bool {
        let v = wide(value);
        let n = name.map(wide);
        let bytes = unsafe { core::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2) };
        let np = n.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null());
        unsafe { RegSetValueExW(key, np, None, REG_SZ, Some(bytes)).is_ok() }
    }

    /// regsvr32: HKLM\Software\Classes\CLSID\{…}\InprocServer32 = this DLL
    /// (ThreadingModel Both). Needs admin.
    #[unsafe(no_mangle)]
    extern "system" fn DllRegisterServer() -> HRESULT {
        let mut path = [0u16; 1024];
        let n = unsafe {
            windows::Win32::System::LibraryLoader::GetModuleFileNameW(Some(HMODULE(MODULE.load(Ordering::SeqCst) as *mut _)), &mut path)
        } as usize;
        if n == 0 {
            return E_FAIL;
        }
        let path = String::from_utf16_lossy(&path[..n]);
        let sub = wide(&format!("Software\\Classes\\CLSID\\{}\\InprocServer32", crate::CLSID_STR));
        let mut key = HKEY::default();
        let r = unsafe {
            RegCreateKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(sub.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None)
        };
        if r.is_err() {
            return HRESULT::from_win32(r.0);
        }
        let ok = set_value(key, None, &path) && set_value(key, Some("ThreadingModel"), "Both");
        unsafe {
            let _ = RegCloseKey(key);
        }
        let name = wide(&format!("Software\\Classes\\CLSID\\{}", crate::CLSID_STR));
        let mut k2 = HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(name.as_ptr()), None, KEY_WRITE, &mut k2) }.is_ok() {
            set_value(k2, None, "Rustglide Camera");
            unsafe {
                let _ = RegCloseKey(k2);
            }
        }
        if ok { S_OK } else { E_FAIL }
    }

    #[unsafe(no_mangle)]
    extern "system" fn DllUnregisterServer() -> HRESULT {
        let name = wide(&format!("Software\\Classes\\CLSID\\{}", crate::CLSID_STR));
        let r = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(name.as_ptr())) };
        if r.is_ok() || r == ERROR_FILE_NOT_FOUND { S_OK } else { HRESULT::from_win32(r.0) }
    }
}
