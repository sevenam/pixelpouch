//! The sound: what the computer plays from `ScreenCaptureKit`, the microphone
//! from `AVFoundation`.

use std::any::Any;
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass as _, define_class, msg_send, sel};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureAudioDataOutput, AVCaptureAudioDataOutputSampleBufferDelegate,
    AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput, AVCaptureOutput, AVCaptureSession,
    AVMediaType, AVMediaTypeAudio,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioStreamBasicDescription, kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMClock, CMSampleBuffer,
    CMTime,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput,
    SCStreamOutputType,
};

use super::streams::{content, wait};
use super::{describe, failed};
use crate::sound::{CHANNELS, SAMPLE_RATE, Track};
use crate::{Error, Result, Signals};

/// How often to look whether the user stopped it instead of answering.
const LOOK: Duration = Duration::from_millis(50);
/// More channels than this are not expected.
const MOST_CHANNELS: usize = 8;

/// Runs until this is dropped.
struct Computer {
    stream: Retained<SCStream>,
    /// The stream doesn't keep it.
    _output: Retained<Output>,
}

impl Drop for Computer {
    fn drop(&mut self) {
        let stopped = wait("could not stop the sound", |done| {
            // SAFETY: it is no more than an error if it doesn't run.
            unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) }
        });
        if let Err(e) = stopped {
            tracing::debug!(error = %e, "the sound had stopped");
        }
    }
}

/// Records to `track` what the computer plays.
#[allow(clippy::cast_possible_wrap)] // small numbers
pub fn computer(track: Arc<Track>) -> Result<Box<dyn Any>> {
    // SAFETY: the numbers are within what the properties take, and the newer
    // ones are only set if there are.
    let (stream, output) = unsafe {
        let config = SCStreamConfiguration::new();
        if !config.respondsToSelector(sel!(setCapturesAudio:)) {
            return Err(Error::Recording("that takes macOS 13 or newer".to_owned()));
        }
        config.setCapturesAudio(true);
        config.setSampleRate(SAMPLE_RATE as isize);
        config.setChannelCount(CHANNELS as isize);
        // There are always pictures too. Nobody looks at these.
        config.setWidth(2);
        config.setHeight(2);
        config.setMinimumFrameInterval(CMTime::new(10, 1));
        // The sound is that of all monitors, whichever it is.
        let display = content()?
            .displays()
            .firstObject()
            .ok_or_else(|| Error::Recording("there is no monitor".to_owned()))?;
        let filter = SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            &display,
            &NSArray::new(),
        );
        let output = Output::new(track);
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            Some(ProtocolObject::from_ref(&*output)),
        );
        let queue = DispatchQueue::new("pixelpouch.sound", None);
        stream
            .addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                SCStreamOutputType::Audio,
                Some(&queue),
            )
            .map_err(failed("macOS doesn't take the settings"))?;
        (stream, output)
    };
    let computer = Computer {
        stream,
        _output: output,
    };
    wait("macOS doesn't start it", |done| {
        // SAFETY: the stream is set up.
        unsafe {
            computer
                .stream
                .startCaptureWithCompletionHandler(Some(done));
        }
    })?;
    Ok(Box::new(computer))
}

/// Runs until this is dropped.
struct Microphone {
    session: Retained<AVCaptureSession>,
    /// Kept by nobody else.
    _output: Retained<Output>,
}

impl Drop for Microphone {
    fn drop(&mut self) {
        // SAFETY: may be called at any time.
        unsafe { self.session.stopRunning() };
    }
}

/// Records the microphone to `track`. Asks the user if it may at first.
pub fn microphone(track: Arc<Track>, signals: &Signals) -> Result<Box<dyn Any>> {
    let none = || Error::Recording("there is none".to_owned());
    // SAFETY: the settings are ones that are documented. The session is only
    // used on this thread, and the output on its queue.
    unsafe {
        let audio = AVMediaTypeAudio.ok_or_else(none)?;
        let device = AVCaptureDevice::defaultDeviceWithMediaType(audio).ok_or_else(none)?;
        allow(audio, signals)?;
        let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
            .map_err(failed("macOS doesn't open it"))?;
        let samples = AVCaptureAudioDataOutput::new();
        samples.setAudioSettings(Some(&settings()));
        let output = Output::new(track);
        let queue = DispatchQueue::new("pixelpouch.microphone", None);
        samples
            .setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*output)), Some(&queue));
        let session = AVCaptureSession::new();
        if !session.canAddInput(&input) || !session.canAddOutput(&samples) {
            return Err(Error::Recording("macOS can't use it".to_owned()));
        }
        session.addInput(&input);
        session.addOutput(&samples);
        session.startRunning();
        let microphone = Microphone {
            session,
            _output: output,
        };
        if !microphone.session.isRunning() {
            return Err(Error::Recording("macOS doesn't start it".to_owned()));
        }
        Ok(Box::new(microphone))
    }
}

/// Fails unless the user allows the microphone.
fn allow(audio: &AVMediaType, signals: &Signals) -> Result<()> {
    // SAFETY: it is the type of a microphone, and the block takes what the
    // method gives.
    let allowed = unsafe {
        match AVCaptureDevice::authorizationStatusForMediaType(audio) {
            AVAuthorizationStatus::Authorized => true,
            AVAuthorizationStatus::NotDetermined => {
                let (tx, rx) = mpsc::channel();
                let answer = RcBlock::new(move |yes: Bool| {
                    let _ = tx.send(yes.as_bool());
                });
                AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &answer);
                loop {
                    match rx.recv_timeout(LOOK) {
                        Ok(yes) => break yes,
                        Err(RecvTimeoutError::Disconnected) => break false,
                        Err(RecvTimeoutError::Timeout) => {
                            if signals.stop.load(Ordering::Relaxed) {
                                return Err(Error::Cancelled);
                            }
                        }
                    }
                }
            }
            _ => false,
        }
    };
    if allowed {
        Ok(())
    } else {
        Err(Error::Recording(
            "macOS doesn't allow it. Turn it on for PixelPouch, or for the terminal if you record \
             from there, in System Settings, under Privacy & Security > Microphone"
                .to_owned(),
        ))
    }
}

/// The samples of the microphone: one channel, as it is one voice.
fn settings() -> Retained<NSDictionary<NSString, AnyObject>> {
    // The names of these constants are also their values.
    let settings = [
        ("AVFormatIDKey", kAudioFormatLinearPCM),
        ("AVSampleRateKey", SAMPLE_RATE),
        ("AVNumberOfChannelsKey", 1),
        ("AVLinearPCMBitDepthKey", 32),
        ("AVLinearPCMIsFloatKey", 1),
        ("AVLinearPCMIsBigEndianKey", 0),
        ("AVLinearPCMIsNonInterleaved", 0),
    ];
    let keys = settings.map(|(key, _)| NSString::from_str(key));
    let values = settings.map(|(_, value)| NSNumber::new_u32(value).into());
    NSDictionary::from_retained_objects(&keys.each_ref().map(|k| &**k), &values)
}

define_class!(
    // SAFETY: `NSObject` asks nothing of subclasses, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Arc<Track>]
    #[derive(Debug)]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output(&self, _: &SCStream, sample: &CMSampleBuffer, _: SCStreamOutputType) {
            add(self.ivars(), sample);
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _: &SCStream, error: &NSError) {
            tracing::warn!(error = %describe(error), "no more sound");
        }
    }

    unsafe impl AVCaptureAudioDataOutputSampleBufferDelegate for Output {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn capture_did_output(
            &self,
            _: &AVCaptureOutput,
            sample: &CMSampleBuffer,
            _: &AVCaptureConnection,
        ) {
            add(self.ivars(), sample);
        }
    }
);

impl Output {
    fn new(track: Arc<Track>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(track);
        // SAFETY: the initializer of `NSObject`.
        unsafe { msg_send![super(this), init] }
    }
}

/// An `AudioBufferList` with room for more than one.
#[repr(C)]
struct Buffers {
    count: u32,
    buffers: [AudioBuffer; MOST_CHANNELS],
}

/// Adds the samples in this buffer.
fn add(track: &Track, sample: &CMSampleBuffer) {
    // SAFETY: the sample is valid, and so is its description if it has one.
    let format = unsafe {
        sample.format_description().and_then(|f| {
            CMAudioFormatDescriptionGetStreamBasicDescription(&f)
                .as_ref()
                .copied()
        })
    };
    if !format.is_some_and(|f| is_expected(&f)) {
        tracing::warn!(?format, "sound in another format");
        return;
    }
    let mut list = Buffers {
        count: 0,
        buffers: [AudioBuffer {
            mNumberChannels: 0,
            mDataByteSize: 0,
            mData: null_mut(),
        }; MOST_CHANNELS],
    };
    let mut block: *mut CMBlockBuffer = null_mut();
    // SAFETY: the list has at least the size that is given. That has to be
    // exactly what is needed, more is an error too.
    let status = unsafe {
        let get = |needed, list, size, block| {
            sample.audio_buffer_list_with_retained_block_buffer(
                needed, list, size, None, None, 0, block,
            )
        };
        let mut size = 0;
        match get(&raw mut size, null_mut(), 0, null_mut()) {
            0 if size <= size_of::<Buffers>() => {
                get(null_mut(), (&raw mut list).cast(), size, &raw mut block)
            }
            status => status,
        }
    };
    // SAFETY: it was retained for us. The samples are in there.
    let block = NonNull::new(block).map(|b| unsafe { CFRetained::from_raw(b) });
    if status != 0 || block.is_none() {
        tracing::warn!(status, "sound that can't be read");
        return;
    }
    // One for each channel, or one with all of them.
    let count = MOST_CHANNELS.min(list.count as usize);
    let planes: Vec<(&[f32], usize)> = list.buffers[..count]
        .iter()
        .filter_map(|b| {
            let data = NonNull::new(b.mData.cast::<f32>()).filter(|d| d.is_aligned())?;
            let length = b.mDataByteSize as usize / size_of::<f32>();
            // SAFETY: that much is there, while `block` is.
            let samples = unsafe { std::slice::from_raw_parts(data.as_ptr(), length) };
            Some((samples, (b.mNumberChannels as usize).max(1)))
        })
        .collect();
    let (left, right) = match planes[..] {
        [] => return,
        // With one channel, both sides hear that.
        [(all, channels)] => ((all, channels), (&all[1.min(channels - 1)..], channels)),
        [left, right, ..] => (left, right),
    };
    let samples = left.0.iter().step_by(left.1);
    let samples = samples.zip(right.0.iter().step_by(right.1));
    #[allow(clippy::cast_precision_loss)]
    let length = Duration::from_secs_f32(samples.len() as f32 / SAMPLE_RATE as f32);
    if let Some(at) = Instant::now().checked_sub(age(sample).unwrap_or(length)) {
        track.add(at, samples.map(|(&l, &r)| [l, r]));
    }
}

fn is_expected(format: &AudioStreamBasicDescription) -> bool {
    let is = |flag| format.mFormatFlags & flag != 0;
    format.mFormatID == kAudioFormatLinearPCM
        && is(kAudioFormatFlagIsFloat)
        && !is(kAudioFormatFlagIsBigEndian)
        && format.mBitsPerChannel == 32
        && (format.mSampleRate - f64::from(SAMPLE_RATE)).abs() < 1.0
        && (is(kAudioFormatFlagIsNonInterleaved) || format.mChannelsPerFrame > 0)
}

/// How long ago the first sample was heard, if the time says something
/// sensible.
fn age(sample: &CMSampleBuffer) -> Option<Duration> {
    // SAFETY: only reads clocks and times.
    let seconds = unsafe {
        CMClock::host_time_clock().time().seconds() - sample.presentation_time_stamp().seconds()
    };
    // Also false if there is no time.
    (0.0..1.0)
        .contains(&seconds)
        .then(|| Duration::from_secs_f64(seconds))
}
