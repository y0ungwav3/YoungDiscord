use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::debug;

pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAME_SAMPLES: usize = 960;
pub const PAYLOAD_TYPE: u8 = 120;

/// Discord's `aead_xchacha20_poly1305_rtpsize` transport.
pub struct Cipher {
    cipher: XChaCha20Poly1305,
    counter: u32,
}

impl Cipher {
    pub fn new(secret: &[u8]) -> Option<Self> {
        if secret.len() != 32 {
            return None;
        }
        let cipher = XChaCha20Poly1305::new_from_slice(secret).ok()?;
        Some(Self { cipher, counter: 0 })
    }

    /// Encrypts the RTP payload; the 4-byte nonce suffix goes to the end.
    pub fn encrypt(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let aad_len = rtp_header_len(packet)?;
        let suffix = self.counter.to_be_bytes();
        self.counter = self.counter.wrapping_add(1);

        let mut nonce_bytes = [0u8; 24];
        nonce_bytes[..4].copy_from_slice(&suffix);
        let nonce = XNonce::try_from(&nonce_bytes[..]).ok()?;
        let (aad, body) = packet.split_at(aad_len);
        let sealed = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: body,
                    aad,
                },
            )
            .ok()?;

        let mut out = Vec::with_capacity(aad_len + sealed.len() + 4);
        out.extend_from_slice(aad);
        out.extend_from_slice(&sealed);
        out.extend_from_slice(&suffix);
        Some(out)
    }

    pub fn decrypt(&self, packet: &[u8]) -> Option<Vec<u8>> {
        let aad_len = rtp_header_len(packet)?;
        if packet.len() < aad_len + 16 + 4 {
            return None;
        }

        let (rest, suffix) = packet.split_at(packet.len() - 4);
        let mut nonce_bytes = [0u8; 24];
        nonce_bytes[..4].copy_from_slice(suffix);
        let nonce = XNonce::try_from(&nonce_bytes[..]).ok()?;
        let (aad, body) = rest.split_at(aad_len);
        let opened = self
            .cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: body,
                    aad,
                },
            )
            .ok()?;

        let mut out = Vec::with_capacity(aad_len + opened.len());
        out.extend_from_slice(aad);
        out.extend_from_slice(&opened);
        Some(out)
    }
}

/// Length of the RTP header (including CSRCs and the extension header).
pub fn rtp_header_len(packet: &[u8]) -> Option<usize> {
    if packet.len() < 12 {
        return None;
    }
    let csrc = (packet[0] & 0x0f) as usize;
    let mut len = 12 + csrc * 4;
    if packet[0] & 0x10 != 0 {
        if packet.len() < len + 4 {
            return None;
        }
        let words = u16::from_be_bytes([packet[len + 2], packet[len + 3]]) as usize;
        len += 4 + words * 4;
    }
    if len > packet.len() {
        return None;
    }
    Some(len)
}

pub struct RtpSender {
    sequence: u16,
    timestamp: u32,
    ssrc: u32,
}

impl RtpSender {
    pub fn new(ssrc: u32) -> Self {
        Self {
            sequence: 0,
            timestamp: 0,
            ssrc,
        }
    }

    pub fn header(&mut self) -> [u8; 12] {
        let mut header = [0u8; 12];
        header[0] = 0x80;
        header[1] = PAYLOAD_TYPE;
        header[2..4].copy_from_slice(&self.sequence.to_be_bytes());
        header[4..8].copy_from_slice(&self.timestamp.to_be_bytes());
        header[8..12].copy_from_slice(&self.ssrc.to_be_bytes());

        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(FRAME_SAMPLES as u32);
        header
    }
}

pub struct Capture {
    pub frames: UnboundedReceiver<Vec<i16>>,
}

pub struct Playback {
    pub frames: UnboundedSender<Vec<i16>>,
}

pub fn start_capture() -> Option<Capture> {
    let (tx, frames) = tokio::sync::mpsc::unbounded_channel();

    std::thread::Builder::new()
        .name("lumen-mic".into())
        .spawn(move || {
            if let Err(err) = capture_thread(tx) {
                debug::log(&format!("audio capture: {err:#}"));
            }
        })
        .ok()?;

    Some(Capture { frames })
}

pub fn start_playback() -> Option<Playback> {
    let (frames, rx) = tokio::sync::mpsc::unbounded_channel();

    std::thread::Builder::new()
        .name("lumen-speaker".into())
        .spawn(move || {
            if let Err(err) = playback_thread(rx) {
                debug::log(&format!("audio playback: {err:#}"));
            }
        })
        .ok()?;

    Some(Playback { frames })
}

fn capture_thread(tx: UnboundedSender<Vec<i16>>) -> Result<()> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| anyhow!("no default microphone"))?;
    let supported = device
        .default_input_config()
        .context("could not read the microphone format")?;

    if supported.sample_rate().0 != SAMPLE_RATE {
        return Err(anyhow!(
            "microphone sample rate {} is not 48000 Hz",
            supported.sample_rate().0
        ));
    }

    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels as usize;

    let stream = match format {
        cpal::SampleFormat::F32 => {
            let mut pending = Vec::new();
            let tx = tx.clone();
            device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    let mut mono = Vec::with_capacity(data.len() / channels);
                    for frame in data.chunks(channels) {
                        let sum: f32 = frame.iter().copied().sum();
                        mono.push(sum / channels as f32);
                    }
                    push_samples_f32(&mono, &mut pending, &tx);
                },
                |err| debug::log(&format!("microphone error: {err}")),
                None,
            )?
        }
        cpal::SampleFormat::I16 => {
            let mut pending = Vec::new();
            let tx = tx.clone();
            device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    let mut mono = Vec::with_capacity(data.len() / channels);
                    for frame in data.chunks(channels) {
                        let sum: i32 = frame.iter().map(|sample| *sample as i32).sum();
                        mono.push(sum as f32 / channels as f32);
                    }
                    push_samples_f32(&mono, &mut pending, &tx);
                },
                |err| debug::log(&format!("microphone error: {err}")),
                None,
            )?
        }
        cpal::SampleFormat::U16 => {
            let mut pending = Vec::new();
            let tx = tx.clone();
            device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    let mut mono = Vec::with_capacity(data.len() / channels);
                    for frame in data.chunks(channels) {
                        let sum: f32 = frame
                            .iter()
                            .map(|sample| *sample as f32 - 32768.0)
                            .sum();
                        mono.push(sum / channels as f32);
                    }
                    push_samples_f32(&mono, &mut pending, &tx);
                },
                |err| debug::log(&format!("microphone error: {err}")),
                None,
            )?
        }
        other => return Err(anyhow!("unsupported microphone sample format {other:?}")),
    };

    stream.play().context("could not start the microphone")?;

    while !tx.is_closed() {
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn push_samples_f32(
    mono: &[f32],
    pending: &mut Vec<i16>,
    tx: &UnboundedSender<Vec<i16>>,
) {
    for sample in mono {
        pending.push((sample.clamp(-1.0, 1.0) * 32767.0) as i16);
    }
    while pending.len() >= FRAME_SAMPLES {
        let frame: Vec<i16> = pending.drain(..FRAME_SAMPLES).collect();
        let _ = tx.send(frame);
    }
}

fn playback_thread(mut rx: UnboundedReceiver<Vec<i16>>) -> Result<()> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("no default speakers"))?;
    let supported = device
        .default_output_config()
        .context("could not read the speaker format")?;

    if supported.sample_rate().0 != SAMPLE_RATE {
        return Err(anyhow!(
            "speakers run at {} Hz, 48000 Hz is required",
            supported.sample_rate().0
        ));
    }

    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels as usize;
    let buffer: Arc<Mutex<VecDeque<i16>>> = Arc::new(Mutex::new(VecDeque::new()));
    let callback_buffer = buffer.clone();

    let stream = match format {
        cpal::SampleFormat::F32 => device.build_output_stream(
            &config,
            move |data: &mut [f32], _| {
                let mut queue = callback_buffer.lock().unwrap();
                for frame in data.chunks_mut(channels) {
                    let sample = queue.pop_front().unwrap_or(0) as f32 / 32768.0;
                    for slot in frame {
                        *slot = sample;
                    }
                }
            },
            |err| debug::log(&format!("speaker error: {err}")),
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_output_stream(
            &config,
            move |data: &mut [i16], _| {
                let mut queue = callback_buffer.lock().unwrap();
                for frame in data.chunks_mut(channels) {
                    let sample = queue.pop_front().unwrap_or(0);
                    for slot in frame {
                        *slot = sample;
                    }
                }
            },
            |err| debug::log(&format!("speaker error: {err}")),
            None,
        )?,
        cpal::SampleFormat::U16 => device.build_output_stream(
            &config,
            move |data: &mut [u16], _| {
                let mut queue = callback_buffer.lock().unwrap();
                for frame in data.chunks_mut(channels) {
                    let sample = (queue.pop_front().unwrap_or(0) as i32 + 32768) as u16;
                    for slot in frame {
                        *slot = sample;
                    }
                }
            },
            |err| debug::log(&format!("speaker error: {err}")),
            None,
        )?,
        other => return Err(anyhow!("unsupported speaker sample format {other:?}")),
    };

    stream.play().context("could not start the speakers")?;

    while let Some(samples) = rx.blocking_recv() {
        let mut queue = buffer.lock().unwrap();
        queue.extend(samples);
        // Keep about a second of audio buffered at most.
        while queue.len() > SAMPLE_RATE as usize {
            queue.pop_front();
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Cipher, RtpSender};

    #[test]
    fn encrypts_and_decrypts_payloads() {
        let mut cipher = Cipher::new(&[7u8; 32]).expect("cipher");
        let mut sender = RtpSender::new(42);
        let header = sender.header();
        let mut packet = header.to_vec();
        packet.extend_from_slice(b"opus-frame");

        let sealed = cipher.encrypt(&packet).expect("encrypt");
        assert_eq!(&sealed[..12], &header);
        assert_eq!(
            cipher.decrypt(&sealed).as_deref(),
            Some(packet.as_slice())
        );
    }

    #[test]
    fn rejects_tampered_packets() {
        let mut cipher = Cipher::new(&[1u8; 32]).expect("cipher");
        let mut sender = RtpSender::new(1);
        let header = sender.header();
        let mut packet = header.to_vec();
        packet.extend_from_slice(b"secret");

        let mut sealed = cipher.encrypt(&packet).expect("encrypt");
        let index = sealed.len() - 8;
        sealed[index] ^= 0xFF;
        assert!(cipher.decrypt(&sealed).is_none());
    }

    #[test]
    fn rtp_header_advances() {
        let mut sender = RtpSender::new(99);
        let first = sender.header();
        let second = sender.header();
        assert_eq!(first[8..12], 99u32.to_be_bytes());
        assert_eq!(second[2..4], 1u16.to_be_bytes());
        assert_eq!(second[4..8], 960u32.to_be_bytes());
    }
}
