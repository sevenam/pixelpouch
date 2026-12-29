//! The sound, from WASAPI: the default microphone, or what goes to the default
//! speakers.

use std::any::Any;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use ::windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_NOT_FOUND};
use ::windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eCapture, eConsole, eRender,
};
use ::windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use ::windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use ::windows::core::{HRESULT, Result};

use super::ticks;
use crate::Error;
use crate::sound::{CHANNELS, SAMPLE_RATE, Track};

/// `WAVE_FORMAT_IEEE_FLOAT`
const FLOAT: u16 = 3;
/// There is no such device.
const NONE: HRESULT = HRESULT::from_win32(ERROR_NOT_FOUND.0);
/// How long Windows may take to open a device.
const PATIENCE: Duration = Duration::from_secs(10);
/// How much Windows keeps until it is fetched.
const BUFFER: Duration = Duration::from_millis(500);
const PAUSE: Duration = Duration::from_millis(10);
/// How often to see whether there is another default device.
const LOOK: Duration = Duration::from_secs(1);

/// Records until it is dropped.
struct Listener {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Records to `track` what the computer plays, or else the microphone.
pub fn listen(track: Arc<Track>, computer: bool) -> crate::Result<Box<dyn Any>> {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new().name("sound".into()).spawn({
        let stop = Arc::clone(&stop);
        move || {
            // SAFETY: undone below, on the same thread.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            run(&track, computer, &stop, &tx);
            if com {
                // SAFETY: nothing of COM is left on this thread.
                unsafe { CoUninitialize() };
            }
        }
    })?;
    let listener = Listener {
        stop,
        thread: Some(thread),
    };
    match rx.recv_timeout(PATIENCE) {
        Ok(Ok(())) => Ok(Box::new(listener)),
        Ok(Err(e)) => Err(Error::Recording(match e.code() {
            NONE if computer => "there are no speakers".to_owned(),
            NONE => "there is none".to_owned(),
            E_ACCESSDENIED if !computer => "Windows doesn't let apps use it. Allow it in the \
                Settings of Windows, under Privacy & security > Microphone"
                .to_owned(),
            _ => e.to_string(),
        })),
        Err(_) => Err(Error::Recording("Windows doesn't answer".to_owned())),
    }
}

/// Records one device after another. Only the first one has to be there.
fn run(track: &Track, computer: bool, stop: &AtomicBool, opened: &mpsc::Sender<Result<()>>) {
    let mut first = true;
    while !stop.load(Ordering::Relaxed) {
        match Device::open(computer) {
            Ok(device) => {
                let _ = opened.send(Ok(()));
                if let Err(e) = device.record(track, stop) {
                    tracing::info!(error = %e, computer, "the sound device is gone");
                }
            }
            Err(e) if first => {
                let _ = opened.send(Err(e));
                return;
            }
            Err(e) => tracing::debug!(error = %e, computer, "no sound device"),
        }
        first = false;
        let start = Instant::now();
        while start.elapsed() < LOOK / 2 && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(PAUSE);
        }
    }
}

struct Device {
    computer: bool,
    devices: IMMDeviceEnumerator,
    id: String,
    client: IAudioClient,
    samples: IAudioCaptureClient,
}

/// The default one, and its name in Windows.
fn default(devices: &IMMDeviceEnumerator, computer: bool) -> Result<(IMMDevice, String)> {
    let flow = if computer { eRender } else { eCapture };
    // SAFETY: the name is valid until it is freed, which is up to us.
    unsafe {
        let device = devices.GetDefaultAudioEndpoint(flow, eConsole)?;
        let name = device.GetId()?;
        let id = String::from_utf16_lossy(name.as_wide());
        CoTaskMemFree(Some(name.as_ptr().cast_const().cast()));
        Ok((device, id))
    }
}

impl Device {
    /// Starts to record the default one.
    fn open(computer: bool) -> Result<Self> {
        let bytes = CHANNELS * 4;
        #[allow(clippy::cast_possible_truncation)] // small numbers
        let format = WAVEFORMATEX {
            wFormatTag: FLOAT,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * bytes,
            nBlockAlign: bytes as u16,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // Windows converts it to that.
        let mut flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if computer {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        // SAFETY: COM is set up on this thread, and the format is valid.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let (device, id) = default(&devices, computer)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                ticks(BUFFER),
                0,
                &raw const format,
                None,
            )?;
            let samples = client.GetService()?;
            client.Start()?;
            Ok(Self {
                computer,
                devices,
                id,
                client,
                samples,
            })
        }
    }

    /// Records until told to stop, or until another device is the default one.
    fn record(&self, track: &Track, stop: &AtomicBool) -> Result<()> {
        let mut looked = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            self.fetch(track)?;
            if looked.elapsed() > LOOK {
                looked = Instant::now();
                if default(&self.devices, self.computer)?.1 != self.id {
                    tracing::info!(computer = self.computer, "another sound device");
                    return Ok(());
                }
            }
            std::thread::sleep(PAUSE);
        }
        Ok(())
    }

    /// Adds what has come in. While nothing plays, nothing does.
    fn fetch(&self, track: &Track) -> Result<()> {
        // SAFETY: the pointers are valid, and the samples are until they are
        // released.
        unsafe {
            while self.samples.GetNextPacketSize()? > 0 {
                let (mut data, mut count, mut flags, mut at) = (null_mut(), 0, 0, 0);
                self.samples.GetBuffer(
                    &raw mut data,
                    &raw mut count,
                    &raw mut flags,
                    None,
                    Some(&raw mut at),
                )?;
                let is = |flag: i32| flags & flag.cast_unsigned() != 0;
                #[allow(clippy::cast_precision_loss)]
                let length = Duration::from_secs_f32(count as f32 / SAMPLE_RATE as f32);
                let age = if is(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0) {
                    None
                } else {
                    age(at)
                };
                if let Some(at) = Instant::now().checked_sub(age.unwrap_or(length)) {
                    let count = count as usize;
                    #[allow(clippy::cast_ptr_alignment)] // checked
                    let data = NonNull::new(data.cast::<[f32; 2]>())
                        .filter(|d| d.is_aligned() && !is(AUDCLNT_BUFFERFLAGS_SILENT.0));
                    match data {
                        Some(data) => {
                            let samples = std::slice::from_raw_parts(data.as_ptr(), count);
                            track.add(at, samples.iter().copied());
                        }
                        None => track.add(at, std::iter::repeat_n([0.0; 2], count)),
                    }
                }
                self.samples.ReleaseBuffer(count)?;
            }
        }
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: has no conditions.
        let _ = unsafe { self.client.Stop() };
    }
}

/// How long ago this was, in 100 nanoseconds of the performance counter, if it
/// is sensible.
fn age(at: u64) -> Option<Duration> {
    let (mut now, mut frequency) = (0, 0);
    // SAFETY: the pointers are valid.
    unsafe {
        QueryPerformanceCounter(&raw mut now).ok()?;
        QueryPerformanceFrequency(&raw mut frequency).ok()?;
    }
    let now = i128::from(now) * 10_000_000 / i128::from(frequency.max(1));
    let age = u64::try_from(now - i128::from(at)).ok()?;
    let age = Duration::from_nanos(age.checked_mul(100)?);
    (age < Duration::from_secs(1)).then_some(age)
}
