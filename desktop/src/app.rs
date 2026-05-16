use std::{
    collections::VecDeque,
    f32::consts::TAU,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use eframe::egui;
use jetmic_protocol::{MAGIC, Packet, PacketKind, StreamStats, declared_packet_len, decode};

use crate::{
    audio::{AudioOutput, WasapiAudioOutput},
    diagnostics::log,
    transport::AoaReceiver,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StreamState {
    Idle,
    Connecting,
    Streaming,
    Error,
}

#[derive(Clone, Debug)]
pub(crate) struct UiState {
    stream_state: StreamState,
    status: String,
    packets_seen: u64,
    packets_lost: u64,
    timestamp_regressions: u64,
    underruns: u64,
    buffer_packets: usize,
    render_padding_ms: usize,
    audio_packets_queued: u64,
    audio_packets_dropped: u64,
    last_peak: i16,
    latency_current_ms: u64,
    latency_p95_ms: u64,
    latency_max_ms: u64,
    last_packet_at: Option<Instant>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            stream_state: StreamState::Idle,
            status: "Idle".to_owned(),
            packets_seen: 0,
            packets_lost: 0,
            timestamp_regressions: 0,
            underruns: 0,
            buffer_packets: 0,
            render_padding_ms: 0,
            audio_packets_queued: 0,
            audio_packets_dropped: 0,
            last_peak: 0,
            latency_current_ms: 0,
            latency_p95_ms: 0,
            latency_max_ms: 0,
            last_packet_at: None,
        }
    }
}

pub struct JetMicApp {
    state: Arc<Mutex<UiState>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl JetMicApp {
    pub fn new(_creation_context: &eframe::CreationContext<'_>) -> Self {
        Self {
            state: Arc::new(Mutex::new(UiState::default())),
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }

    fn start(&mut self) {
        if self.worker.is_some() {
            log("app", "start ignored: worker is already running");
            return;
        }

        log("app", "start requested");
        self.stop.store(false, Ordering::Relaxed);
        let state = Arc::clone(&self.state);
        let stop = Arc::clone(&self.stop);

        self.worker = Some(thread::spawn(move || {
            log("app", "receiver worker started");
            set_state(&state, StreamState::Connecting, "Opening USB accessory");
            if let Err(err) = run_receiver(state.clone(), stop) {
                log("app", format!("receiver worker failed: {err:#}"));
                let mut state = state.lock().unwrap();
                state.stream_state = StreamState::Error;
                state.status = err.to_string();
            }
            log("app", "receiver worker exited");
        }));
    }

    fn stop(&mut self) {
        log("app", "stop requested");
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            match worker.join() {
                Ok(()) => log("app", "receiver worker joined"),
                Err(_) => log("app", "receiver worker panicked while joining"),
            }
        }
        set_state(&self.state, StreamState::Idle, "Stopped");
    }
}

impl Drop for JetMicApp {
    fn drop(&mut self) {
        self.stop();
    }
}

impl eframe::App for JetMicApp {
    fn update(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        context.request_repaint_after(Duration::from_millis(33));

        let snapshot = self.state.lock().unwrap().clone();
        egui::TopBottomPanel::top("toolbar").show(context, |ui| {
            ui.horizontal(|ui| {
                let can_start = self.worker.is_none();
                if ui
                    .add_enabled(can_start, egui::Button::new("Start"))
                    .on_hover_text("Open USB accessory stream")
                    .clicked()
                {
                    self.start();
                }

                if ui
                    .add_enabled(!can_start, egui::Button::new("Stop"))
                    .on_hover_text("Stop receiver")
                    .clicked()
                {
                    self.stop();
                }

                ui.separator();
                ui.label(format!("{:?}", snapshot.stream_state));
                ui.label(&snapshot.status);
            });
        });

        egui::CentralPanel::default().show(context, |ui| {
            ui.heading("JetMic Receiver");
            ui.add_space(12.0);
            egui::Grid::new("stats").num_columns(2).show(ui, |ui| {
                ui.label("Sample rate");
                ui.label("48000 Hz");
                ui.end_row();

                ui.label("Packet duration");
                ui.label("2 ms");
                ui.end_row();

                ui.label("Packets seen");
                ui.label(snapshot.packets_seen.to_string());
                ui.end_row();

                ui.label("Packets lost");
                ui.label(snapshot.packets_lost.to_string());
                ui.end_row();

                ui.label("Timestamp regressions");
                ui.label(snapshot.timestamp_regressions.to_string());
                ui.end_row();

                ui.label("Audio underruns");
                ui.label(snapshot.underruns.to_string());
                ui.end_row();

                ui.label("Buffered packets");
                ui.label(snapshot.buffer_packets.to_string());
                ui.end_row();

                ui.label("Desktop buffered");
                ui.label(format!(
                    "{} ms queue + {} ms WASAPI",
                    snapshot.buffer_packets * jetmic_protocol::FRAME_DURATION_US as usize / 1_000,
                    snapshot.render_padding_ms
                ));
                ui.end_row();

                ui.label("Audio packets queued");
                ui.label(snapshot.audio_packets_queued.to_string());
                ui.end_row();

                ui.label("Audio packets dropped");
                ui.label(snapshot.audio_packets_dropped.to_string());
                ui.end_row();

                ui.label("Peak level");
                ui.label(format!(
                    "{} / 32767 ({:.1}%)",
                    snapshot.last_peak,
                    snapshot.last_peak as f32 * 100.0 / i16::MAX as f32
                ));
                ui.end_row();

                ui.label("Capture jitter");
                ui.label(format!(
                    "{} ms current / {} ms p95 / {} ms max",
                    snapshot.latency_current_ms, snapshot.latency_p95_ms, snapshot.latency_max_ms
                ));
                ui.end_row();

                ui.label("Last packet age");
                ui.label(
                    snapshot
                        .last_packet_at
                        .map(|instant| format!("{} ms", instant.elapsed().as_millis()))
                        .unwrap_or_else(|| "never".to_owned()),
                );
                ui.end_row();
            });
        });
    }
}

fn run_receiver(state: Arc<Mutex<UiState>>, stop: Arc<AtomicBool>) -> anyhow::Result<()> {
    log("app", "creating audio channel");
    let (audio_tx, audio_rx) = bounded::<Vec<i16>>(16);
    if synthetic_tone_enabled() {
        return run_synthetic_tone(state, stop, audio_tx, audio_rx);
    }

    log("app", "opening USB transport");
    let mut transport = AoaReceiver::open()?;
    log("app", "starting WASAPI output");
    let output = WasapiAudioOutput::start(audio_rx.clone(), state.clone())?;
    let mut stats = StreamStats::default();
    let mut previous_packet: Option<Packet> = None;
    let mut read_buffer =
        vec![0_u8; jetmic_protocol::HEADER_LEN + jetmic_protocol::PCM_BYTES_PER_PACKET];
    let mut packet_buffer = Vec::<u8>::with_capacity(read_buffer.len() * 2);
    let mut latency_stats = LatencyStats::default();

    set_state(&state, StreamState::Streaming, "Streaming");
    log("app", "streaming loop started");

    while !stop.load(Ordering::Relaxed) {
        let read = transport.read_packet(&mut read_buffer)?;
        log("packet", format!("USB bulk read {read} bytes"));
        packet_buffer.extend_from_slice(&read_buffer[..read]);

        while let Some(packet) = next_packet(&mut packet_buffer)? {
            if packet.kind == PacketKind::Audio {
                stats.observe(previous_packet.as_ref(), &packet);
                previous_packet = Some(packet.clone());
                let audio_stats = send_audio(&audio_tx, &audio_rx, packet.payload);

                let mut state = state.lock().unwrap();
                state.packets_seen = stats.packets_seen;
                state.packets_lost = stats.packets_lost;
                state.timestamp_regressions = stats.timestamp_regressions;
                state.buffer_packets = output.buffered_packets();
                state.render_padding_ms = output.render_padding_ms();
                state.audio_packets_queued = state.audio_packets_queued.saturating_add(1);
                state.audio_packets_dropped = state
                    .audio_packets_dropped
                    .saturating_add(audio_stats.dropped_packets);
                state.last_peak = audio_stats.peak;
                let latency_ms =
                    latency_stats.push_capture_timestamp(packet.monotonic_timestamp_us);
                state.latency_current_ms = latency_ms;
                state.latency_p95_ms = latency_stats.p95();
                state.latency_max_ms = latency_stats.max();
                state.last_packet_at = Some(Instant::now());
                if state.audio_packets_queued % 250 == 0 {
                    log(
                        "packet",
                        format!(
                            "audio queued packets={} peak={} lost={} underruns={} buffered={}",
                            state.audio_packets_queued,
                            state.last_peak,
                            state.packets_lost,
                            state.underruns,
                            state.buffer_packets
                        ),
                    );
                }
            } else {
                log(
                    "packet",
                    format!(
                        "control packet kind={:?} sequence={} payload={} bytes",
                        packet.kind,
                        packet.sequence,
                        packet.payload.len()
                    ),
                );
            }
        }
    }

    log("app", "streaming loop stopped by user");
    Ok(())
}

fn run_synthetic_tone(
    state: Arc<Mutex<UiState>>,
    stop: Arc<AtomicBool>,
    audio_tx: Sender<Vec<i16>>,
    audio_rx: Receiver<Vec<i16>>,
) -> anyhow::Result<()> {
    log("app", "starting synthetic tone mode");
    let output = WasapiAudioOutput::start(audio_rx.clone(), state.clone())?;
    set_state(&state, StreamState::Streaming, "Synthetic 1 kHz tone");

    let mut phase = 0.0_f32;
    let step = TAU * 1_000.0 / jetmic_protocol::SAMPLE_RATE_HZ as f32;
    let amplitude = 0.15_f32 * i16::MAX as f32;
    let mut packets = 0_u64;
    let mut dropped = 0_u64;

    while !stop.load(Ordering::Relaxed) {
        while audio_tx.len() < 12 && !stop.load(Ordering::Relaxed) {
            let mut samples = Vec::with_capacity(jetmic_protocol::SAMPLES_PER_PACKET);
            for _ in 0..jetmic_protocol::SAMPLES_PER_PACKET {
                samples.push((phase.sin() * amplitude).round() as i16);
                phase += step;
                if phase >= TAU {
                    phase -= TAU;
                }
            }

            let peak = samples
                .iter()
                .map(|sample| sample.saturating_abs())
                .max()
                .unwrap_or(0);
            match audio_tx.try_send(samples) {
                Ok(()) => {}
                Err(TrySendError::Full(samples)) => {
                    if audio_rx.try_recv().is_ok() {
                        dropped += 1;
                    }
                    if audio_tx.try_send(samples).is_err() {
                        dropped += 1;
                    }
                }
                Err(TrySendError::Disconnected(_)) => break,
            }
            packets = packets.saturating_add(1);

            {
                let mut state = state.lock().unwrap();
                state.packets_seen = packets;
                state.audio_packets_queued = packets;
                state.audio_packets_dropped = dropped;
                state.last_peak = peak;
                state.buffer_packets = output.buffered_packets();
                state.render_padding_ms = output.render_padding_ms();
                state.last_packet_at = Some(Instant::now());
            }
        }

        thread::sleep(Duration::from_millis(1));
    }

    log("app", "synthetic tone stopped");
    Ok(())
}

fn push_audio_fresh(
    audio_tx: &Sender<Vec<i16>>,
    audio_rx: &Receiver<Vec<i16>>,
    samples: Vec<i16>,
) -> u64 {
    match audio_tx.try_send(samples) {
        Ok(()) => 0,
        Err(TrySendError::Full(samples)) => {
            let mut dropped = 0;
            if audio_rx.try_recv().is_ok() {
                dropped += 1;
            }
            if let Err(err) = audio_tx.try_send(samples) {
                dropped += 1;
                log("packet", format!("audio queue push failed/dropped: {err}"));
            }
            dropped
        }
        Err(TrySendError::Disconnected(_)) => {
            log("packet", "audio queue disconnected; dropping packet");
            1
        }
    }
}

fn next_packet(buffer: &mut Vec<u8>) -> anyhow::Result<Option<Packet>> {
    if buffer.len() < jetmic_protocol::HEADER_LEN {
        return Ok(None);
    }

    if let Some(offset) = buffer
        .windows(MAGIC.len())
        .position(|window| window == MAGIC)
    {
        if offset > 0 {
            log(
                "packet",
                format!("discarding {offset} bytes before packet magic"),
            );
            buffer.drain(..offset);
        }
    } else {
        let keep = MAGIC.len().saturating_sub(1).min(buffer.len());
        let dropped = buffer.len().saturating_sub(keep);
        if dropped > 0 {
            log(
                "packet",
                format!("discarding {dropped} bytes while searching for packet magic"),
            );
        }
        buffer.drain(..buffer.len() - keep);
        return Ok(None);
    }

    if buffer.len() < jetmic_protocol::HEADER_LEN {
        return Ok(None);
    }

    let packet_len = declared_packet_len(buffer).map_err(|err| {
        log("packet", format!("declared packet length failed: {err}"));
        err
    })?;
    if buffer.len() < packet_len {
        log(
            "packet",
            format!(
                "partial packet buffered: have {} bytes, need {packet_len}",
                buffer.len()
            ),
        );
        return Ok(None);
    }

    let packet_bytes: Vec<u8> = buffer.drain(..packet_len).collect();
    let packet = decode(&packet_bytes).map_err(|err| {
        log(
            "packet",
            format!("packet decode failed for {packet_len} bytes: {err}"),
        );
        err
    })?;
    log(
        "packet",
        format!(
            "decoded packet kind={:?} sequence={} payload={} bytes",
            packet.kind,
            packet.sequence,
            packet.payload.len()
        ),
    );
    Ok(Some(packet))
}

struct AudioPacketStats {
    peak: i16,
    dropped_packets: u64,
}

fn send_audio(
    audio_tx: &Sender<Vec<i16>>,
    audio_rx: &Receiver<Vec<i16>>,
    payload: Vec<u8>,
) -> AudioPacketStats {
    let samples: Vec<i16> = payload
        .chunks_exact(2)
        .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
        .collect();
    let peak = samples
        .iter()
        .map(|sample| sample.saturating_abs())
        .max()
        .unwrap_or(0);
    let dropped_packets = push_audio_fresh(audio_tx, audio_rx, samples);
    AudioPacketStats {
        peak,
        dropped_packets,
    }
}

fn set_state(state: &Arc<Mutex<UiState>>, stream_state: StreamState, status: impl Into<String>) {
    let status = status.into();
    log("state", format!("{stream_state:?}: {status}"));
    let mut state = state.lock().unwrap();
    state.stream_state = stream_state;
    state.status = status;
}

pub(crate) fn increment_underruns(state: &Arc<Mutex<UiState>>) {
    log("audio", "output underrun");
    state.lock().unwrap().underruns += 1;
}

#[derive(Default)]
struct LatencyStats {
    values: VecDeque<u64>,
    first_capture_timestamp_us: Option<u64>,
    first_arrival: Option<Instant>,
    min_relative_delay_us: Option<i128>,
}

impl LatencyStats {
    fn push_capture_timestamp(&mut self, capture_timestamp_us: u64) -> u64 {
        let first_capture_timestamp_us = *self
            .first_capture_timestamp_us
            .get_or_insert(capture_timestamp_us);
        let first_arrival = *self.first_arrival.get_or_insert_with(Instant::now);

        let capture_elapsed_us =
            capture_timestamp_us.saturating_sub(first_capture_timestamp_us) as i128;
        let arrival_elapsed_us = first_arrival.elapsed().as_micros() as i128;
        let relative_delay_us = arrival_elapsed_us - capture_elapsed_us;
        let min_relative_delay_us = self
            .min_relative_delay_us
            .map(|current| current.min(relative_delay_us))
            .unwrap_or(relative_delay_us);
        self.min_relative_delay_us = Some(min_relative_delay_us);

        let jitter_ms = relative_delay_us
            .saturating_sub(min_relative_delay_us)
            .max(0) as u64
            / 1_000;
        self.values.push_back(jitter_ms);
        while self.values.len() > 512 {
            self.values.pop_front();
        }
        jitter_ms
    }

    fn p95(&self) -> u64 {
        if self.values.is_empty() {
            return 0;
        }
        let mut values: Vec<_> = self.values.iter().copied().collect();
        values.sort_unstable();
        let index = ((values.len() - 1) as f32 * 0.95).round() as usize;
        values[index]
    }

    fn max(&self) -> u64 {
        self.values.iter().copied().max().unwrap_or(0)
    }
}

fn synthetic_tone_enabled() -> bool {
    std::env::args().any(|arg| arg == "--synthetic-tone")
}
