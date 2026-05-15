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

use jetmic_protocol::{Packet, PacketKind, encode, hello_payload};

static ENGINE: OnceLock<Mutex<Option<Engine>>> = OnceLock::new();

struct Engine {
    running: std::sync::Arc<AtomicBool>,
    worker: JoinHandle<()>,
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_printmint_jetmic_NativeBridge_start(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    fd: libc::c_int,
) {
    stop_engine();

    let running = std::sync::Arc::new(AtomicBool::new(true));
    let worker_running = running.clone();
    let worker = thread::spawn(move || {
        let file = unsafe { File::from_raw_fd(fd) };
        let mut stream = UsbStream::new(file);
        let _ = stream.send(PacketKind::Hello, hello_payload());
        run_aaudio_capture(worker_running, stream);
    });

    *ENGINE.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(Engine { running, worker });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_printmint_jetmic_NativeBridge_stop(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
) {
    stop_engine();
}

fn stop_engine() {
    if let Some(engine) = ENGINE.get().and_then(|slot| slot.lock().unwrap().take()) {
        engine.running.store(false, Ordering::Release);
        let _ = engine.worker.join();
    }
}

struct UsbStream {
    file: File,
    sequence: u64,
}

impl UsbStream {
    fn new(file: File) -> Self {
        Self { file, sequence: 0 }
    }

    fn send(&mut self, kind: PacketKind, payload: Vec<u8>) -> std::io::Result<()> {
        let packet = Packet {
            kind,
            sequence: self.sequence,
            monotonic_timestamp_us: timestamp_us(),
            payload,
        };
        self.sequence = self.sequence.wrapping_add(1);
        self.file
            .write_all(&encode(&packet).expect("JetMic packet must encode"))
    }
}

fn run_aaudio_capture(running: std::sync::Arc<AtomicBool>, stream: UsbStream) {
    let (tx, rx) = sync_channel::<Vec<u8>>(2);
    let writer_running = running.clone();
    let writer = thread::spawn(move || {
        let mut stream = stream;
        let _ = stream.send(PacketKind::Hello, hello_payload());
        while writer_running.load(Ordering::Acquire) {
            match rx.recv_timeout(std::time::Duration::from_millis(10)) {
                Ok(payload) => {
                    let _ = stream.send(PacketKind::Audio, payload);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let context = Box::into_raw(Box::new(CallbackContext {
        running: running.clone(),
        tx,
    }));

    unsafe {
        let mut builder: *mut AAudioStreamBuilder = ptr::null_mut();
        if AAudio_createStreamBuilder(&mut builder) != AAUDIO_OK {
            drop(Box::from_raw(context));
            return;
        }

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
        if AAudioStreamBuilder_openStream(builder, &mut audio_stream) == AAUDIO_OK {
            let _ = AAudioStream_requestStart(audio_stream);
            while running.load(Ordering::Acquire) {
                thread::sleep(std::time::Duration::from_millis(10));
            }
            let _ = AAudioStream_requestStop(audio_stream);
            AAudioStream_close(audio_stream);
        }

        AAudioStreamBuilder_delete(builder);
        drop(Box::from_raw(context));
        let _ = writer.join();
    }
}

struct CallbackContext {
    running: std::sync::Arc<AtomicBool>,
    tx: SyncSender<Vec<u8>>,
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
    let payload =
        unsafe { std::slice::from_raw_parts(audio_data as *const u8, bytes_len) }.to_vec();

    match context.tx.try_send(payload) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {}
        Err(TrySendError::Disconnected(_)) => return AAUDIO_CALLBACK_RESULT_STOP,
    }

    AAUDIO_CALLBACK_RESULT_CONTINUE
}

fn timestamp_us() -> u64 {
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
