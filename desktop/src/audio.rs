use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use cpal::{
    SampleRate, Stream,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use crossbeam_channel::Receiver;

use crate::app::increment_underruns;

pub trait AudioOutput {
    fn buffered_packets(&self) -> usize;
}

pub struct CpalAudioOutput {
    _stream: Stream,
    buffered_packets: Arc<AtomicUsize>,
}

impl CpalAudioOutput {
    pub fn start(
        audio_rx: Receiver<Vec<i16>>,
        ui_state: Arc<std::sync::Mutex<crate::app::UiState>>,
    ) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .context("no default output device available")?;

        let config = cpal::StreamConfig {
            channels: 1,
            sample_rate: SampleRate(jetmic_protocol::SAMPLE_RATE_HZ),
            buffer_size: cpal::BufferSize::Fixed(jetmic_protocol::SAMPLES_PER_PACKET as u32),
        };

        let buffered_packets = Arc::new(AtomicUsize::new(0));
        let callback_buffered_packets = Arc::clone(&buffered_packets);
        let callback_state = Arc::clone(&ui_state);
        let mut queue = VecDeque::<Vec<i16>>::with_capacity(2);
        let mut current_packet = Vec::<i16>::new();
        let mut cursor = 0usize;

        let stream = device.build_output_stream(
            &config,
            move |out: &mut [i16], _| {
                while let Ok(packet) = audio_rx.try_recv() {
                    if queue.len() == 2 {
                        queue.pop_front();
                    }
                    queue.push_back(packet);
                }
                callback_buffered_packets.store(queue.len(), Ordering::Relaxed);

                for sample in out {
                    if cursor >= current_packet.len() {
                        current_packet = queue.pop_front().unwrap_or_default();
                        callback_buffered_packets.store(queue.len(), Ordering::Relaxed);
                        cursor = 0;
                        if current_packet.is_empty() {
                            increment_underruns(&callback_state);
                        }
                    }

                    *sample = current_packet.get(cursor).copied().unwrap_or(0);
                    cursor += 1;
                }
            },
            move |err| eprintln!("audio output error: {err}"),
            Some(Duration::from_millis(20)),
        )?;

        stream.play()?;

        Ok(Self {
            _stream: stream,
            buffered_packets,
        })
    }
}

impl AudioOutput for CpalAudioOutput {
    fn buffered_packets(&self) -> usize {
        self.buffered_packets.load(Ordering::Relaxed)
    }
}
