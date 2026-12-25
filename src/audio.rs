use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// List names of available audio input devices.
pub fn list_input_devices() -> Result<Vec<String>> {
    let host = cpal::default_host();
    let devices = host
        .input_devices()
        .context("failed to enumerate input devices")?;
    let mut names = Vec::new();
    for device in devices {
        let name = device.name().unwrap_or_else(|_| "<unknown>".to_string());
        names.push(name);
    }
    Ok(names)
}

/// A recording in memory, converted to 16-bit signed PCM.
#[derive(Debug, Clone)]
pub struct RecordedAudio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

impl RecordedAudio {
    pub fn duration_secs(&self) -> f64 {
        let channels = u32::from(self.channels.max(1));
        let frames = self.samples.len() as f64 / f64::from(channels);
        frames / f64::from(self.sample_rate.max(1))
    }

    pub fn wav_bytes(&self) -> Vec<u8> {
        wav_bytes(self.sample_rate, self.channels, &self.samples)
    }

    pub fn write_wav(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create {}", parent.display()))?;
            }
        }
        std::fs::write(path, self.wav_bytes())
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }
}

/// Microphone recorder backed by `cpal`. Call `stop()` to finish.
pub struct Recorder {
    stream: Option<cpal::Stream>,
    samples: Arc<Mutex<Vec<i16>>>,
    stream_error: Arc<OnceLock<cpal::StreamError>>,
    sample_rate: u32,
    channels: u16,
}

fn stream_error_handler(error: Arc<OnceLock<cpal::StreamError>>) -> impl FnMut(cpal::StreamError) {
    move |err| {
        // Keep the first failure even if callbacks later resume delivering samples.
        let _ = error.set(err);
    }
}

impl Recorder {
    pub fn start_default() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| anyhow!("no default input device available"))?;
        let supported = device
            .default_input_config()
            .context("failed to get default input config")?;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let sample_rate = config.sample_rate.0;
        let channels = config.channels;

        let samples: Arc<Mutex<Vec<i16>>> = Arc::new(Mutex::new(Vec::new()));
        let stream_error = Arc::new(OnceLock::new());
        let err_fn = stream_error_handler(stream_error.clone());

        let stream = match sample_format {
            SampleFormat::F32 => {
                let sink = samples.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[f32], _| {
                        let converted: Vec<i16> = data
                            .iter()
                            .map(|&sample| (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                            .collect();
                        if let Ok(mut sink) = sink.lock() {
                            sink.extend(converted);
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::I16 => {
                let sink = samples.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[i16], _| {
                        if let Ok(mut sink) = sink.lock() {
                            sink.extend_from_slice(data);
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::U16 => {
                let sink = samples.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[u16], _| {
                        let converted: Vec<i16> = data
                            .iter()
                            .map(|&sample| (sample as i32 - 32_768) as i16)
                            .collect();
                        if let Ok(mut sink) = sink.lock() {
                            sink.extend(converted);
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            other => {
                return Err(anyhow!(
                    "unsupported input sample format {other:?}; supported: f32, i16, u16"
                ))
            }
        };

        stream.play().context("failed to start recording")?;
        Ok(Self {
            stream: Some(stream),
            samples,
            stream_error,
            sample_rate,
            channels,
        })
    }

    /// Stop the microphone stream and return the captured audio.
    pub fn stop(mut self) -> Result<RecordedAudio> {
        // Drop the stream before inspecting its callbacks' final state.
        drop(self.stream.take());
        if let Some(error) = self.stream_error.get() {
            return Err(anyhow!("audio stream error: {error}"));
        }
        let mut samples = self
            .samples
            .lock()
            .map_err(|_| anyhow!("audio sample buffer poisoned"))?;
        Ok(RecordedAudio {
            sample_rate: self.sample_rate,
            channels: self.channels,
            samples: std::mem::take(&mut *samples),
        })
    }
}

/// Encode 16-bit PCM samples as a RIFF/WAVE file.
pub fn wav_bytes(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let channels = channels.max(1);
    let data_len = (samples.len() * 2) as u32;
    let byte_rate = sample_rate * u32::from(channels) * 2;
    let block_align = channels * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder() -> Recorder {
        Recorder {
            stream: None,
            samples: Arc::new(Mutex::new(vec![1, -1, 2, -2])),
            stream_error: Arc::default(),
            sample_rate: 16_000,
            channels: 1,
        }
    }

    #[test]
    fn stream_failure_discards_even_a_nonempty_recording() {
        let recorder = recorder();
        let mut on_error = stream_error_handler(recorder.stream_error.clone());
        on_error(cpal::StreamError::DeviceNotAvailable);
        let err = recorder
            .stop()
            .expect_err("partial audio must not reach STT");
        assert!(err.to_string().contains("audio stream"));
    }

    #[test]
    fn clean_stop_preserves_recorded_samples() {
        let audio = recorder().stop().unwrap();
        assert_eq!(audio.samples, [1, -1, 2, -2]);
        assert_eq!((audio.sample_rate, audio.channels), (16_000, 1));
    }

    #[test]
    fn builds_valid_wav_header() {
        let samples = vec![1i16, -1, 2, -2];
        let wav = wav_bytes(16_000, 1, &samples);
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 8);
    }

    #[test]
    fn computes_duration_and_handles_stereo() {
        let audio = RecordedAudio {
            sample_rate: 16_000,
            channels: 2,
            samples: vec![0; 32_000],
        };
        assert!((audio.duration_secs() - 1.0).abs() < 1e-9);
        let wav = audio.wav_bytes();
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 2);
    }
}
