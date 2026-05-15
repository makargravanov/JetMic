use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Sender, unbounded};
use eframe::egui;
use jetmic_protocol::{Packet, PacketKind, StreamStats, decode};

use crate::{
    audio::{AudioOutput, CpalAudioOutput},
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
            return;
        }

        self.stop.store(false, Ordering::Relaxed);
        let state = Arc::clone(&self.state);
        let stop = Arc::clone(&self.stop);

        self.worker = Some(thread::spawn(move || {
            set_state(&state, StreamState::Connecting, "Opening USB accessory");
            if let Err(err) = run_receiver(state.clone(), stop) {
                let mut state = state.lock().unwrap();
                state.stream_state = StreamState::Error;
                state.status = err.to_string();
            }
        }));
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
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
            });
        });
    }
}

fn run_receiver(state: Arc<Mutex<UiState>>, stop: Arc<AtomicBool>) -> anyhow::Result<()> {
    let (audio_tx, audio_rx) = unbounded::<Vec<i16>>();
    let output = CpalAudioOutput::start(audio_rx, state.clone())?;
    let mut transport = AoaReceiver::open()?;
    let mut stats = StreamStats::default();
    let mut previous_packet: Option<Packet> = None;
    let mut frame = vec![0_u8; jetmic_protocol::HEADER_LEN + jetmic_protocol::PCM_BYTES_PER_PACKET];

    set_state(&state, StreamState::Streaming, "Streaming");

    while !stop.load(Ordering::Relaxed) {
        let read = transport.read_packet(&mut frame)?;
        let packet = decode(&frame[..read])?;

        if packet.kind == PacketKind::Audio {
            stats.observe(previous_packet.as_ref(), &packet);
            previous_packet = Some(packet.clone());
            send_audio(&audio_tx, packet.payload);

            let mut state = state.lock().unwrap();
            state.packets_seen = stats.packets_seen;
            state.packets_lost = stats.packets_lost;
            state.timestamp_regressions = stats.timestamp_regressions;
            state.buffer_packets = output.buffered_packets();
            state.last_packet_at = Some(Instant::now());
        }
    }

    Ok(())
}

fn send_audio(audio_tx: &Sender<Vec<i16>>, payload: Vec<u8>) {
    let samples: Vec<i16> = payload
        .chunks_exact(2)
        .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
        .collect();
    let _ = audio_tx.try_send(samples);
}

fn set_state(state: &Arc<Mutex<UiState>>, stream_state: StreamState, status: impl Into<String>) {
    let mut state = state.lock().unwrap();
    state.stream_state = stream_state;
    state.status = status.into();
}

pub(crate) fn increment_underruns(state: &Arc<Mutex<UiState>>) {
    state.lock().unwrap().underruns += 1;
}
