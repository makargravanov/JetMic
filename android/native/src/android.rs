use std::{
    fs::File,
    io::Write,
    os::fd::FromRawFd,
    ptr,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use jetmic_protocol::{PacketKind, encode_parts_into, hello_payload};
use log::{debug, error, info, warn};

static ENGINE: OnceLock<Mutex<Option<Engine>>> = OnceLock::new();
static LOGGER: OnceLock<()> = OnceLock::new();

struct Engine {
    running: std::sync::Arc<AtomicBool>,
    _worker: JoinHandle<()>,
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_gh_makargravanov_NativeBridge_start(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    fd: libc::c_int,
) {
    init_logging();
    info!("JNI start called with fd={fd}");
    let result = std::panic::catch_unwind(|| {
        stop_engine();

        let running = std::sync::Arc::new(AtomicBool::new(true));
        let worker_running = running.clone();
        let worker = thread::spawn(move || {
            if let Err(payload) = std::panic::catch_unwind(|| {
                info!("native worker starting; taking ownership of accessory fd={fd}");
                let file = unsafe { File::from_raw_fd(fd) };
                let stream = UsbStream::new(file);
                run_aaudio_capture(worker_running, stream);
                info!("native worker exited");
            }) {
                error!("native worker panicked: {payload:?}");
            }
        });

        *ENGINE.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(Engine {
            running,
            _worker: worker,
        });
    });
    if let Err(payload) = result {
        error!("JNI start panicked: {payload:?}");
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_gh_makargravanov_NativeBridge_stop(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
) {
    init_logging();
    info!("JNI stop called");
    stop_engine();
}

fn stop_engine() {
    if let Some(engine) = ENGINE.get().and_then(|slot| slot.lock().unwrap().take()) {
        info!("stopping existing native engine");
        engine.running.store(false, Ordering::Release);
    } else {
        debug!("stop requested but native engine is not running");
    }
}

fn init_logging() {
    LOGGER.get_or_init(|| {
        #[cfg(target_os = "android")]
        android_logger::init_once(
            android_logger::Config::default()
                .with_tag("JetMicNative")
                .with_max_level(android_log_level()),
        );
    });
}

#[cfg(all(target_os = "android", debug_assertions))]
fn android_log_level() -> log::LevelFilter {
    log::LevelFilter::Debug
}

#[cfg(all(target_os = "android", not(debug_assertions)))]
fn android_log_level() -> log::LevelFilter {
    log::LevelFilter::Warn
}

struct UsbStream {
    file: File,
    sequence: u64,
    encoded: Vec<u8>,
}

impl UsbStream {
    fn new(file: File) -> Self {
        Self {
            file,
            sequence: 0,
            encoded: Vec::with_capacity(
                jetmic_protocol::HEADER_LEN + jetmic_protocol::PCM_BYTES_PER_PACKET,
            ),
        }
    }

    fn send(&mut self, kind: PacketKind, payload: Vec<u8>) -> std::io::Result<()> {
        self.send_payload(kind, timestamp_us(), &payload)
    }

    fn send_payload(
        &mut self,
        kind: PacketKind,
        monotonic_timestamp_us: u64,
        payload: &[u8],
    ) -> std::io::Result<()> {
        let sequence = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);
        encode_parts_into(
            kind,
            sequence,
            monotonic_timestamp_us,
            payload,
            &mut self.encoded,
        )
        .expect("JetMic packet must encode");
        let result = self.file.write_all(&self.encoded);
        if let Err(err) = &result {
            error!(
                "USB write failed kind={kind:?} sequence={} encoded_bytes={}: {err}",
                sequence,
                self.encoded.len()
            );
        } else if kind != PacketKind::Audio || sequence % 250 == 0 {
            debug!(
                "USB write ok kind={kind:?} sequence={} payload_bytes={} encoded_bytes={}",
                sequence,
                payload.len(),
                self.encoded.len()
            );
        }
        result
    }
}

fn run_aaudio_capture(running: std::sync::Arc<AtomicBool>, stream: UsbStream) {
    info!("starting AAudio capture pipeline");
    let (tx, rx) = sync_channel::<CapturedPacket>(2);
    let writer_running = running.clone();
    let writer = thread::spawn(move || {
        let mut stream = stream;
        info!("USB writer thread started");
        if let Err(err) = stream.send(PacketKind::Hello, hello_payload()) {
            error!("failed to send hello packet: {err}");
            return;
        }
        while writer_running.load(Ordering::Acquire) {
            match rx.recv_timeout(std::time::Duration::from_millis(10)) {
                Ok(packet) => {
                    if let Err(err) = stream.send_payload(
                        PacketKind::Audio,
                        packet.timestamp_us,
                        packet.payload(),
                    ) {
                        error!("failed to send audio packet: {err}");
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    warn!("audio callback channel disconnected");
                    break;
                }
            }
        }
        info!("USB writer thread exited");
    });

    let context = Box::into_raw(Box::new(CallbackContext {
        running: running.clone(),
        tx,
    }));

    unsafe {
        let mut builder: *mut AAudioStreamBuilder = ptr::null_mut();
        let create_result = AAudio_createStreamBuilder(&mut builder);
        if create_result != AAUDIO_OK {
            error!("AAudio_createStreamBuilder failed: {create_result}");
            drop(Box::from_raw(context));
            return;
        }
        info!("AAudio builder created");

        info!(
            "configuring AAudio input: sample_rate={} channels={} format=PCM_I16 performance=LOW_LATENCY sharing=EXCLUSIVE frames_per_callback={}",
            jetmic_protocol::SAMPLE_RATE_HZ,
            jetmic_protocol::CHANNELS,
            jetmic_protocol::SAMPLES_PER_PACKET
        );
        AAudioStreamBuilder_setDirection(builder, AAUDIO_DIRECTION_INPUT);
        AAudioStreamBuilder_setSampleRate(builder, jetmic_protocol::SAMPLE_RATE_HZ as i32);
        AAudioStreamBuilder_setChannelCount(builder, jetmic_protocol::CHANNELS as i32);
        AAudioStreamBuilder_setFormat(builder, AAUDIO_FORMAT_PCM_I16);
        AAudioStreamBuilder_setPerformanceMode(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
        AAudioStreamBuilder_setSharingMode(builder, AAUDIO_SHARING_MODE_EXCLUSIVE);
        AAudioStreamBuilder_setFramesPerDataCallback(
            builder,
            jetmic_protocol::SAMPLES_PER_PACKET as i32,
        );
        AAudioStreamBuilder_setDataCallback(builder, Some(audio_callback), context.cast());

        let mut audio_stream: *mut AAudioStream = ptr::null_mut();
        let open_result = AAudioStreamBuilder_openStream(builder, &mut audio_stream);
        if open_result == AAUDIO_OK {
            info!("AAudio stream opened");
            let start_result = AAudioStream_requestStart(audio_stream);
            if start_result == AAUDIO_OK {
                info!("AAudio stream started");
            } else {
                error!("AAudioStream_requestStart failed: {start_result}");
            }
            while running.load(Ordering::Acquire) {
                thread::sleep(std::time::Duration::from_millis(10));
            }
            let stop_result = AAudioStream_requestStop(audio_stream);
            if stop_result == AAUDIO_OK {
                info!("AAudio stream stop requested");
            } else {
                warn!("AAudioStream_requestStop returned: {stop_result}");
            }
            let close_result = AAudioStream_close(audio_stream);
            if close_result == AAUDIO_OK {
                info!("AAudio stream closed");
            } else {
                warn!("AAudioStream_close returned: {close_result}");
            }
        } else {
            error!("AAudioStreamBuilder_openStream failed: {open_result}");
        }

        let delete_result = AAudioStreamBuilder_delete(builder);
        if delete_result != AAUDIO_OK {
            warn!("AAudioStreamBuilder_delete returned: {delete_result}");
        }
        drop(Box::from_raw(context));
        let _ = writer.join();
        info!("AAudio capture pipeline stopped");
    }
}

struct CallbackContext {
    running: std::sync::Arc<AtomicBool>,
    tx: SyncSender<CapturedPacket>,
}

const MAX_CAPTURE_PAYLOAD_BYTES: usize = jetmic_protocol::PCM_BYTES_PER_PACKET * 4;

struct CapturedPacket {
    timestamp_us: u64,
    payload_len: usize,
    payload: [u8; MAX_CAPTURE_PAYLOAD_BYTES],
}

impl CapturedPacket {
    fn payload(&self) -> &[u8] {
        &self.payload[..self.payload_len]
    }
}

unsafe extern "C" fn audio_callback(
    _stream: *mut AAudioStream,
    user_data: *mut libc::c_void,
    audio_data: *mut libc::c_void,
    num_frames: i32,
) -> i32 {
    let context = unsafe { &*(user_data as *const CallbackContext) };
    if !context.running.load(Ordering::Acquire) {
        return AAUDIO_CALLBACK_RESULT_STOP;
    }

    let bytes_len = num_frames as usize
        * jetmic_protocol::CHANNELS as usize
        * jetmic_protocol::BYTES_PER_SAMPLE as usize;
    if bytes_len > MAX_CAPTURE_PAYLOAD_BYTES {
        return AAUDIO_CALLBACK_RESULT_CONTINUE;
    }

    let pcm = unsafe { std::slice::from_raw_parts(audio_data as *const u8, bytes_len) };
    let mut packet = CapturedPacket {
        timestamp_us: timestamp_us(),
        payload_len: bytes_len,
        payload: [0; MAX_CAPTURE_PAYLOAD_BYTES],
    };
    packet.payload[..bytes_len].copy_from_slice(pcm);
    match context.tx.try_send(packet) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {}
        Err(TrySendError::Disconnected(_)) => return AAUDIO_CALLBACK_RESULT_STOP,
    }

    AAUDIO_CALLBACK_RESULT_CONTINUE
}

fn timestamp_us() -> u64 {
    #[cfg(target_os = "android")]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        if result == 0 {
            return ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000;
        }
    }

    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

#[allow(non_camel_case_types)]
type aaudio_result_t = i32;

#[repr(C)]
struct AAudioStreamBuilder {
    _private: [u8; 0],
}

#[repr(C)]
struct AAudioStream {
    _private: [u8; 0],
}

const AAUDIO_OK: aaudio_result_t = 0;
const AAUDIO_DIRECTION_INPUT: i32 = 1;
const AAUDIO_FORMAT_PCM_I16: i32 = 1;
const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
const AAUDIO_SHARING_MODE_EXCLUSIVE: i32 = 1;
const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;
const AAUDIO_CALLBACK_RESULT_STOP: i32 = 1;

#[link(name = "aaudio")]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> aaudio_result_t;
    fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> aaudio_result_t;
    fn AAudioStreamBuilder_setDirection(builder: *mut AAudioStreamBuilder, direction: i32);
    fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, sample_rate: i32);
    fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, channel_count: i32);
    fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: i32);
    fn AAudioStreamBuilder_setPerformanceMode(builder: *mut AAudioStreamBuilder, mode: i32);
    fn AAudioStreamBuilder_setSharingMode(builder: *mut AAudioStreamBuilder, mode: i32);
    fn AAudioStreamBuilder_setFramesPerDataCallback(
        builder: *mut AAudioStreamBuilder,
        frame_count: i32,
    );
    fn AAudioStreamBuilder_setDataCallback(
        builder: *mut AAudioStreamBuilder,
        callback: Option<
            unsafe extern "C" fn(
                *mut AAudioStream,
                *mut libc::c_void,
                *mut libc::c_void,
                i32,
            ) -> i32,
        >,
        user_data: *mut libc::c_void,
    );
    fn AAudioStreamBuilder_openStream(
        builder: *mut AAudioStreamBuilder,
        stream: *mut *mut AAudioStream,
    ) -> aaudio_result_t;
    fn AAudioStream_requestStart(stream: *mut AAudioStream) -> aaudio_result_t;
    fn AAudioStream_requestStop(stream: *mut AAudioStream) -> aaudio_result_t;
    fn AAudioStream_close(stream: *mut AAudioStream) -> aaudio_result_t;
}
