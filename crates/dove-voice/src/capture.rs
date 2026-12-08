//! The default microphone through cpal, delivered as 16 kHz mono f32 into the
//! session's buffer, with a level event every 1/30 s.

use crate::level::LevelMeter;
use crate::resample::{Resampler, downmix};
use crate::{Control, SAMPLE_RATE, VoiceEvent};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, ErrorKind, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};
use smol::channel::Sender;
use std::sync::{Arc, Mutex};

/// Recording while alive; dropping it releases the microphone. Stays on the
/// thread that opened it (cpal streams aren't `Send` everywhere).
pub(crate) struct Capture {
    _stream: Stream,
}

/// Open the default input device and start recording into `audio`.
/// Fatal stream errors later on end the session through `control`. The
/// error is the event that ends the stream ([`describe`]).
pub(crate) fn start(
    audio: Arc<Mutex<Vec<f32>>>,
    events: Sender<VoiceEvent>,
    control: Arc<Control>,
) -> Result<Capture, VoiceEvent> {
    let host = cpal::default_host();
    let device = host.default_input_device().ok_or_else(|| VoiceEvent::Error(NO_MICROPHONE.into()))?;
    let supported = device.default_input_config().map_err(|e| describe(&e))?;
    let config = supported.config();
    log::info!(
        "voice: recording {} ch {} Hz {:?} from {}",
        config.channels,
        config.sample_rate,
        supported.sample_format(),
        device.description().map_or_else(|_| "the default input".into(), |d| d.to_string())
    );
    let sink = Sink {
        channels: usize::from(config.channels.max(1)),
        resampler: Resampler::new(config.sample_rate, SAMPLE_RATE),
        meter: LevelMeter::new(SAMPLE_RATE),
        mono: Vec::new(),
        resampled: Vec::new(),
        audio,
        events,
    };
    let on_error = move |error: cpal::Error| match error.kind() {
        ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => log::debug!("voice: {error}"),
        _ => control.fail(describe(&error)),
    };
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, &config, sink, on_error),
        SampleFormat::I16 => build::<i16>(&device, &config, sink, on_error),
        SampleFormat::I32 => build::<i32>(&device, &config, sink, on_error),
        SampleFormat::U16 => build::<u16>(&device, &config, sink, on_error),
        SampleFormat::I8 => build::<i8>(&device, &config, sink, on_error),
        SampleFormat::U8 => build::<u8>(&device, &config, sink, on_error),
        SampleFormat::F64 => build::<f64>(&device, &config, sink, on_error),
        other => {
            return Err(VoiceEvent::Error(format!("The microphone delivers audio as {other}, which dove can't record.")));
        },
    }
    .map_err(|e| describe(&e))?;
    stream.play().map_err(|e| describe(&e))?;
    Ok(Capture { _stream: stream })
}

fn build<T>(
    device: &Device,
    config: &StreamConfig,
    mut sink: Sink,
    on_error: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    device.build_input_stream::<T, _, _>(*config, move |data: &[T], _: &cpal::InputCallbackInfo| sink.push(data), on_error, None)
}

/// The audio callback's state.
struct Sink {
    channels: usize,
    resampler: Resampler,
    meter: LevelMeter,
    /// Scratch buffers, reused between callbacks.
    mono: Vec<f32>,
    resampled: Vec<f32>,
    audio: Arc<Mutex<Vec<f32>>>,
    events: Sender<VoiceEvent>,
}

impl Sink {
    fn push<T>(&mut self, data: &[T])
    where
        T: Sample,
        f32: FromSample<T>,
    {
        self.mono.clear();
        downmix(data, self.channels, &mut self.mono);
        self.resampled.clear();
        self.resampler.process(&self.mono, &mut self.resampled);
        let events = &self.events;
        self.meter.push(&self.resampled, |level| {
            let _ = events.try_send(VoiceEvent::Level(level));
        });
        if let Ok(mut audio) = self.audio.lock() {
            audio.extend_from_slice(&self.resampled);
        }
    }
}

const NO_MICROPHONE: &str = "No microphone found. Connect one, or choose a default input device in your sound settings.";

#[cfg(target_os = "windows")]
const PERMISSION_DENIED: &str = "Dove isn't allowed to use the microphone. Turn on microphone access for desktop apps in Windows Settings > Privacy & security > Microphone.";
#[cfg(target_os = "macos")]
const PERMISSION_DENIED: &str =
    "Dove isn't allowed to use the microphone. Allow it in System Settings > Privacy & Security > Microphone.";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const PERMISSION_DENIED: &str =
    "Dove isn't allowed to use the microphone. Check that your user may access audio devices.";

/// A cpal error as the event that ends the stream: a sentence for the
/// composer, as [`VoiceEvent::MicrophoneDenied`] when access was refused.
fn describe(error: &cpal::Error) -> VoiceEvent {
    let text = error.to_string();
    let lower = text.to_lowercase();
    // WASAPI reports a privacy-blocked microphone as a generic backend error
    // carrying E_ACCESSDENIED.
    if error.kind() == ErrorKind::PermissionDenied
        || lower.contains("access is denied")
        || lower.contains("0x80070005")
        || lower.contains("os error 5)")
    {
        return VoiceEvent::MicrophoneDenied(PERMISSION_DENIED.into());
    }
    VoiceEvent::Error(match error.kind() {
        ErrorKind::DeviceNotAvailable => "The microphone isn't available. It may have been unplugged.".into(),
        ErrorKind::DeviceBusy => "The microphone is busy in another app. Close it and try again.".into(),
        ErrorKind::HostUnavailable => "No audio system is available to record from.".into(),
        ErrorKind::StreamInvalidated => "The microphone's settings changed while recording. Try again.".into(),
        _ => format!("The microphone couldn't be used: {text}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_microphone_is_an_event_of_its_own() {
        let denied = describe(&cpal::Error::new(ErrorKind::PermissionDenied));
        assert_eq!(denied, VoiceEvent::MicrophoneDenied(PERMISSION_DENIED.into()));
        assert!(matches!(describe(&cpal::Error::new(ErrorKind::DeviceBusy)), VoiceEvent::Error(_)));
    }
}
