use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Receiver, TryRecvError};
use windows::Win32::{
    Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    Media::{
        Audio::{
            AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_RESOURCES_INVALIDATED,
            AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE, IAudioClient,
            IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
            PKEY_AudioEngine_DeviceFormat, PKEY_AudioEngine_OEMFormat, WAVE_FORMAT_PCM,
            WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
        },
        KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE},
        Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT},
    },
    System::{
        Com::StructuredStorage::{PROPVARIANT, PropVariantClear},
        Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            CoUninitialize, STGM_READ,
        },
        Threading::{CreateEventW, INFINITE, WaitForSingleObject},
        Variant::{VT_BLOB, VT_LPWSTR},
    },
};
use windows::core::Error as WindowsError;

use crate::{app::increment_underruns, diagnostics::log};

const REFERENCE_TIME_PER_SECOND: i64 = 10_000_000;
const TARGET_BUFFER_PACKETS: usize = 2;
const SPEAKER_FRONT_LEFT: u32 = 0x1;
const SPEAKER_FRONT_RIGHT: u32 = 0x2;
const WASAPI_RESTART_DELAY: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AudioShareMode {
    Shared,
    Exclusive,
}

pub fn list_audio_devices() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .context("failed to initialize COM")?;
    }
    let _com = ComGuard;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("failed to create WASAPI device enumerator")?;
    let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
        .context("failed to enumerate active render endpoints")?;
    let count = unsafe { devices.GetCount()? };
    println!("Active Windows render endpoints:");
    for index in 0..count {
        let device = unsafe { devices.Item(index)? };
        let name =
            device_friendly_name(&device).unwrap_or_else(|err| format!("<name error: {err}>"));
        println!("  [{index}] {name}");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum OutputSampleFormat {
    Float32,
    I16,
    I24Packed,
    I24In32,
    I32,
}

#[derive(Clone, Copy)]
struct OutputFormat {
    name: &'static str,
    sample_format: OutputSampleFormat,
    sample_rate: u32,
    channels: u16,
    wave: OutputWaveFormat,
}

#[derive(Clone, Copy)]
enum OutputWaveFormat {
    Ex(WAVEFORMATEX),
    Extensible(WAVEFORMATEXTENSIBLE),
}

impl OutputWaveFormat {
    fn as_waveformatex(&self) -> *const WAVEFORMATEX {
        match self {
            Self::Ex(format) => format,
            Self::Extensible(format) => &format.Format,
        }
    }
}

pub trait AudioOutput {
    fn buffered_packets(&self) -> usize;
    fn render_padding_ms(&self) -> usize;
}

pub struct WasapiAudioOutput {
    worker: Option<std::thread::JoinHandle<()>>,
    buffered_packets: Arc<AtomicUsize>,
    render_padding_ms: Arc<AtomicUsize>,
}

impl WasapiAudioOutput {
    pub fn start(
        audio_rx: Receiver<Vec<i16>>,
        ui_state: Arc<std::sync::Mutex<crate::app::UiState>>,
    ) -> Result<Self> {
        let buffered_packets = Arc::new(AtomicUsize::new(0));
        let worker_buffered_packets = Arc::clone(&buffered_packets);
        let render_padding_ms = Arc::new(AtomicUsize::new(0));
        let worker_render_padding_ms = Arc::clone(&render_padding_ms);

        let (startup_tx, startup_rx) = std::sync::mpsc::channel();
        let startup = StartupSignal::new(startup_tx);
        log("audio", "spawning WASAPI worker");
        let worker = std::thread::spawn(move || {
            run_wasapi_recovering(
                audio_rx,
                ui_state,
                worker_buffered_packets,
                worker_render_padding_ms,
                startup,
            );
        });

        match startup_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => {
                log("audio", "WASAPI worker reported started");
                Ok(Self {
                    worker: Some(worker),
                    buffered_packets,
                    render_padding_ms,
                })
            }
            Ok(Err(err)) => {
                log("audio", format!("WASAPI startup failed: {err}"));
                let _ = worker.join();
                Err(anyhow!(err))
            }
            Err(_) => {
                log(
                    "audio",
                    "WASAPI startup did not report within 3 seconds; keeping worker",
                );
                Ok(Self {
                    worker: Some(worker),
                    buffered_packets,
                    render_padding_ms,
                })
            }
        }
    }
}

impl Drop for WasapiAudioOutput {
    fn drop(&mut self) {
        let _ = self.worker.take();
    }
}

impl AudioOutput for WasapiAudioOutput {
    fn buffered_packets(&self) -> usize {
        self.buffered_packets.load(Ordering::Relaxed)
    }

    fn render_padding_ms(&self) -> usize {
        self.render_padding_ms.load(Ordering::Relaxed)
    }
}

#[derive(Clone)]
struct StartupSignal {
    sent: Arc<std::sync::atomic::AtomicBool>,
    tx: std::sync::mpsc::Sender<Result<(), String>>,
}

impl StartupSignal {
    fn new(tx: std::sync::mpsc::Sender<Result<(), String>>) -> Self {
        Self {
            sent: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            tx,
        }
    }

    fn send_ok(&self) {
        if !self.sent.swap(true, Ordering::Relaxed) {
            let _ = self.tx.send(Ok(()));
        }
    }

    fn send_err(&self, err: String) {
        if !self.sent.swap(true, Ordering::Relaxed) {
            let _ = self.tx.send(Err(err));
        }
    }
}

fn run_wasapi_recovering(
    audio_rx: Receiver<Vec<i16>>,
    ui_state: Arc<std::sync::Mutex<crate::app::UiState>>,
    buffered_packets: Arc<AtomicUsize>,
    render_padding_ms: Arc<AtomicUsize>,
    startup: StartupSignal,
) {
    loop {
        match run_wasapi(
            audio_rx.clone(),
            Arc::clone(&ui_state),
            Arc::clone(&buffered_packets),
            Arc::clone(&render_padding_ms),
            startup.clone(),
        ) {
            Ok(()) => return,
            Err(err) if is_recoverable_wasapi_error(&err) => {
                log(
                    "audio",
                    format!("WASAPI output invalidated, restarting exclusive stream: {err:#}"),
                );
                std::thread::sleep(WASAPI_RESTART_DELAY);
            }
            Err(err) => {
                let message = err.to_string();
                startup.send_err(message.clone());
                log("audio", format!("WASAPI output stopped: {err:#}"));
                return;
            }
        }
    }
}

fn is_recoverable_wasapi_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<WindowsError>().is_some_and(|err| {
            err.code() == AUDCLNT_E_RESOURCES_INVALIDATED
                || err.code() == AUDCLNT_E_DEVICE_INVALIDATED
        })
    }) || {
        let message = err.to_string();
        message.contains("0x88890026") || message.contains("0x88890004")
    }
}

fn run_wasapi(
    audio_rx: Receiver<Vec<i16>>,
    ui_state: Arc<std::sync::Mutex<crate::app::UiState>>,
    buffered_packets: Arc<AtomicUsize>,
    render_padding_ms: Arc<AtomicUsize>,
    startup: StartupSignal,
) -> Result<()> {
    log("audio", "initializing COM for WASAPI worker");
    let share_mode = audio_share_mode();
    log("audio", format!("WASAPI share mode: {share_mode:?}"));
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .context("failed to initialize COM")?;
    }
    let _com = ComGuard;

    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("failed to create WASAPI device enumerator")?;
    log("audio", "created WASAPI device enumerator");
    let device = select_render_device(&enumerator)?;
    let device_name =
        device_friendly_name(&device).unwrap_or_else(|err| format!("<name error: {err}>"));
    log("audio", format!("selected render endpoint: {device_name}"));
    let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .context("failed to activate WASAPI audio client")?;
    log("audio", "activated WASAPI audio client");

    let mut default_period = 0_i64;
    let mut minimum_period = 0_i64;
    unsafe {
        audio_client.GetDevicePeriod(Some(&mut default_period), Some(&mut minimum_period))?;
    }
    log(
        "audio",
        format!(
            "device periods default={} us minimum={} us",
            reference_time_to_us(default_period),
            reference_time_to_us(minimum_period)
        ),
    );

    let format = select_supported_format(&device, &audio_client, share_mode)?;
    log(
        "audio",
        format!(
            "selected output format {}: {:?} {} Hz {} ch",
            format.name, format.sample_format, format.sample_rate, format.channels
        ),
    );
    let period = initialize_event_stream(
        &audio_client,
        format,
        minimum_period,
        default_period,
        share_mode,
    )?;
    log(
        "audio",
        format!(
            "initialized {share_mode:?} event stream period={} us",
            reference_time_to_us(period)
        ),
    );

    let event = unsafe { CreateEventW(None, false, false, None) }
        .context("failed to create WASAPI event")?;
    if event.is_invalid() {
        bail!("failed to create WASAPI event handle");
    }
    let _event_guard = HandleGuard(event);

    unsafe {
        audio_client.SetEventHandle(event)?;
    }
    log("audio", "WASAPI event handle set");

    let render_client: IAudioRenderClient =
        unsafe { audio_client.GetService() }.context("failed to get WASAPI render client")?;
    let buffer_frames = unsafe { audio_client.GetBufferSize()? };
    log(
        "audio",
        format!("WASAPI render buffer frames={buffer_frames}"),
    );
    write_silence(&render_client, buffer_frames, format)?;

    unsafe {
        audio_client.Start()?;
    }
    let _stream_guard = StreamGuard(audio_client.clone());
    log("audio", "WASAPI stream started");
    startup.send_ok();

    let mut samples = SampleQueue::new(format.sample_rate, buffer_frames);

    loop {
        let wait_result = unsafe { WaitForSingleObject(event, INFINITE) };
        if wait_result != WAIT_OBJECT_0 {
            bail!("WASAPI event wait failed");
        }

        loop {
            match audio_rx.try_recv() {
                Ok(packet) => samples.push_packet(packet),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    log(
                        "audio",
                        "audio channel disconnected; stopping WASAPI worker",
                    );
                    return Ok(());
                }
            }
        }
        buffered_packets.store(samples.buffered_packets(), Ordering::Relaxed);

        let padding = unsafe { audio_client.GetCurrentPadding()? };
        render_padding_ms.store(
            (padding as usize * 1_000 / format.sample_rate as usize).max(0),
            Ordering::Relaxed,
        );
        let frames_available = buffer_frames.saturating_sub(padding);
        if frames_available == 0 {
            continue;
        }

        let data = unsafe { render_client.GetBuffer(frames_available)? };
        write_audio_frames(
            data,
            frames_available,
            format,
            &mut samples,
            &buffered_packets,
            &ui_state,
        );

        unsafe {
            render_client.ReleaseBuffer(frames_available, 0)?;
        }
    }
}

fn select_supported_format(
    device: &IMMDevice,
    audio_client: &IAudioClient,
    share_mode: AudioShareMode,
) -> Result<OutputFormat> {
    if share_mode == AudioShareMode::Shared {
        let format = get_mix_output_format(audio_client)?
            .context("shared WASAPI output device did not return a supported mix format")?;
        log(
            "audio",
            format!(
                "using shared mix format {}: {:?} {} Hz {} ch",
                format.name, format.sample_format, format.sample_rate, format.channels
            ),
        );
        return Ok(format);
    }

    let mut candidates = Vec::new();
    candidates.extend(get_property_output_formats(device)?);
    if let Some(mix_format) = get_mix_output_format(audio_client)? {
        candidates.push(mix_format);
    }
    candidates.extend([
        OutputFormat {
            name: "WAVEFORMATEX float32 48k stereo",
            sample_format: OutputSampleFormat::Float32,
            sample_rate: jetmic_protocol::SAMPLE_RATE_HZ,
            channels: 2,
            wave: OutputWaveFormat::Ex(stereo_f32_waveformatex(jetmic_protocol::SAMPLE_RATE_HZ)),
        },
        OutputFormat {
            name: "WAVEFORMATEXTENSIBLE float32 48k stereo",
            sample_format: OutputSampleFormat::Float32,
            sample_rate: jetmic_protocol::SAMPLE_RATE_HZ,
            channels: 2,
            wave: OutputWaveFormat::Extensible(stereo_f32_extensible(
                jetmic_protocol::SAMPLE_RATE_HZ,
            )),
        },
        OutputFormat {
            name: "WAVEFORMATEX i16 48k stereo",
            sample_format: OutputSampleFormat::I16,
            sample_rate: jetmic_protocol::SAMPLE_RATE_HZ,
            channels: 2,
            wave: OutputWaveFormat::Ex(stereo_i16_waveformatex(jetmic_protocol::SAMPLE_RATE_HZ)),
        },
        OutputFormat {
            name: "WAVEFORMATEXTENSIBLE i16 48k stereo",
            sample_format: OutputSampleFormat::I16,
            sample_rate: jetmic_protocol::SAMPLE_RATE_HZ,
            channels: 2,
            wave: OutputWaveFormat::Extensible(stereo_i16_extensible(
                jetmic_protocol::SAMPLE_RATE_HZ,
            )),
        },
    ]);

    let mut unsupported = Vec::new();
    for candidate in candidates {
        log(
            "audio",
            format!(
                "testing exclusive format {}: {:?} {} Hz {} ch",
                candidate.name, candidate.sample_format, candidate.sample_rate, candidate.channels
            ),
        );
        let result = unsafe {
            audio_client
                .IsFormatSupported(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    candidate.wave.as_waveformatex(),
                    None,
                )
                .ok()
        };
        match result {
            Ok(()) => {
                log("audio", format!("format supported: {}", candidate.name));
                return Ok(candidate);
            }
            Err(err) => {
                log(
                    "audio",
                    format!("format unsupported {}: {err}", candidate.name),
                );
                unsupported.push(format!("{}: {err}", candidate.name));
            }
        }
    }

    bail!(
        "default output device does not support any tested exclusive output format; tried {}",
        unsupported.join(", ")
    )
}

fn initialize_event_stream(
    audio_client: &IAudioClient,
    format: OutputFormat,
    minimum_period: i64,
    default_period: i64,
    share_mode: AudioShareMode,
) -> Result<i64> {
    if share_mode == AudioShareMode::Shared {
        let period = default_period.max(packet_duration_reference_time(format.sample_rate));
        log(
            "audio",
            format!(
                "trying shared event initialize format={} buffer={} us",
                format.name,
                reference_time_to_us(period)
            ),
        );
        unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                period,
                0,
                format.wave.as_waveformatex(),
                None,
            )?;
        }
        log("audio", "shared event initialize ok");
        return Ok(period);
    }

    let target_period = minimum_period.max(packet_duration_reference_time(format.sample_rate));
    let mut candidates = vec![target_period];
    if default_period != target_period {
        candidates.push(default_period);
    }

    let mut failures = Vec::new();
    for period in candidates {
        log(
            "audio",
            format!(
                "trying exclusive event initialize format={} period={} us",
                format.name,
                reference_time_to_us(period)
            ),
        );
        let result = unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                period,
                period,
                format.wave.as_waveformatex(),
                None,
            )
        };
        match result {
            Ok(()) => {
                log(
                    "audio",
                    format!(
                        "exclusive event initialize ok at {} us",
                        reference_time_to_us(period)
                    ),
                );
                return Ok(period);
            }
            Err(err) => {
                log(
                    "audio",
                    format!(
                        "exclusive event initialize failed at {} us: {err}",
                        reference_time_to_us(period)
                    ),
                );
                failures.push(format!("{} us: {err}", reference_time_to_us(period)));
            }
        }
    }

    bail!(
        "failed to initialize WASAPI exclusive event stream using {}; tried {}",
        format.name,
        failures.join(", ")
    )
}

fn get_property_output_formats(device: &IMMDevice) -> Result<Vec<OutputFormat>> {
    let property_store = unsafe { device.OpenPropertyStore(STGM_READ) }
        .context("failed to open endpoint property store")?;
    let mut formats = Vec::new();

    if let Some(format) = read_property_wave_format(
        &property_store,
        &PKEY_AudioEngine_DeviceFormat,
        "PKEY_AudioEngine_DeviceFormat",
    )? {
        formats.push(format);
    }

    if let Some(format) = read_property_wave_format(
        &property_store,
        &PKEY_AudioEngine_OEMFormat,
        "PKEY_AudioEngine_OEMFormat",
    )? {
        formats.push(format);
    }

    Ok(formats)
}

fn select_render_device(enumerator: &IMMDeviceEnumerator) -> Result<IMMDevice> {
    let Some(selector) = output_device_selector() else {
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .context("failed to get default render endpoint")?;
        log("audio", "using default render endpoint");
        return Ok(device);
    };

    let selector_lower = selector.to_ascii_lowercase();
    let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
        .context("failed to enumerate active render endpoints")?;
    let count = unsafe { devices.GetCount()? };
    let mut available = Vec::new();
    for index in 0..count {
        let device = unsafe { devices.Item(index)? };
        let name = device_friendly_name(&device).unwrap_or_else(|_| "<unknown>".to_owned());
        log("audio", format!("render endpoint [{index}] {name}"));
        if name.to_ascii_lowercase().contains(&selector_lower) {
            log(
                "audio",
                format!("using render endpoint [{index}] {name} matched by '{selector}'"),
            );
            return Ok(device);
        }
        available.push(name);
    }

    bail!(
        "no active render endpoint contains '{}'; available: {}",
        selector,
        available.join(", ")
    )
}

fn output_device_selector() -> Option<String> {
    std::env::args()
        .find_map(|arg| arg.strip_prefix("--output-device=").map(str::to_owned))
        .or_else(|| {
            let mut args = std::env::args();
            while let Some(arg) = args.next() {
                if arg == "--output-device" {
                    return args.next();
                }
            }
            None
        })
}

fn device_friendly_name(device: &IMMDevice) -> Result<String> {
    let property_store = unsafe { device.OpenPropertyStore(STGM_READ) }
        .context("failed to open endpoint property store")?;
    let mut prop = unsafe { property_store.GetValue(&PKEY_Device_FriendlyName) }
        .context("failed to read PKEY_Device_FriendlyName")?;
    let result = propvariant_lpwstr(&prop).context("invalid PKEY_Device_FriendlyName");
    unsafe {
        PropVariantClear(&mut prop)?;
    }
    result
}

fn propvariant_lpwstr(prop: &PROPVARIANT) -> Result<String> {
    let vt = unsafe { prop.Anonymous.Anonymous.vt };
    if vt != VT_LPWSTR {
        bail!("friendly name property has vt={vt:?}, expected VT_LPWSTR");
    }
    let value = unsafe { prop.Anonymous.Anonymous.Anonymous.pwszVal };
    if value.is_null() {
        bail!("friendly name property is null");
    }
    unsafe { value.to_string() }.context("failed to convert endpoint friendly name")
}

fn read_property_wave_format(
    property_store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore,
    key: &windows::Win32::Foundation::PROPERTYKEY,
    name: &'static str,
) -> Result<Option<OutputFormat>> {
    let mut prop = unsafe { property_store.GetValue(key) }
        .with_context(|| format!("failed to read {name}"))?;
    let result = parse_wave_format_propvariant(&prop, name);
    unsafe {
        PropVariantClear(&mut prop)?;
    }
    result
}

fn parse_wave_format_propvariant(
    prop: &PROPVARIANT,
    name: &'static str,
) -> Result<Option<OutputFormat>> {
    let vt = unsafe { prop.Anonymous.Anonymous.vt };
    if vt != VT_BLOB {
        return Ok(None);
    }

    let blob = unsafe { prop.Anonymous.Anonymous.Anonymous.blob };
    if blob.pBlobData.is_null() || blob.cbSize < std::mem::size_of::<WAVEFORMATEX>() as u32 {
        return Ok(None);
    }

    let bytes = unsafe { std::slice::from_raw_parts(blob.pBlobData, blob.cbSize as usize) };
    parse_wave_format_bytes(bytes, name)
}

fn parse_wave_format_bytes(bytes: &[u8], name: &'static str) -> Result<Option<OutputFormat>> {
    let base = unsafe { (bytes.as_ptr() as *const WAVEFORMATEX).read_unaligned() };
    if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16
        && bytes.len() >= std::mem::size_of::<WAVEFORMATEXTENSIBLE>()
    {
        let extensible =
            unsafe { (bytes.as_ptr() as *const WAVEFORMATEXTENSIBLE).read_unaligned() };
        return Ok(
            classify_extensible(extensible).map(|sample_format| OutputFormat {
                name,
                sample_format,
                sample_rate: extensible.Format.nSamplesPerSec,
                channels: extensible.Format.nChannels,
                wave: OutputWaveFormat::Extensible(extensible),
            }),
        );
    }

    Ok(
        classify_waveformatex(base).map(|sample_format| OutputFormat {
            name,
            sample_format,
            sample_rate: base.nSamplesPerSec,
            channels: base.nChannels,
            wave: OutputWaveFormat::Ex(base),
        }),
    )
}

fn get_mix_output_format(audio_client: &IAudioClient) -> Result<Option<OutputFormat>> {
    let ptr = unsafe { audio_client.GetMixFormat()? };
    if ptr.is_null() {
        return Ok(None);
    }

    let format = unsafe { *ptr };
    let output_format = if format.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 {
        let extensible = unsafe { *(ptr as *const WAVEFORMATEXTENSIBLE) };
        classify_extensible(extensible).map(|sample_format| OutputFormat {
            name: "GetMixFormat native",
            sample_format,
            sample_rate: extensible.Format.nSamplesPerSec,
            channels: extensible.Format.nChannels,
            wave: OutputWaveFormat::Extensible(extensible),
        })
    } else {
        classify_waveformatex(format).map(|sample_format| OutputFormat {
            name: "GetMixFormat native",
            sample_format,
            sample_rate: format.nSamplesPerSec,
            channels: format.nChannels,
            wave: OutputWaveFormat::Ex(format),
        })
    };

    unsafe {
        CoTaskMemFree(Some(ptr.cast()));
    }
    Ok(output_format)
}

fn classify_waveformatex(format: WAVEFORMATEX) -> Option<OutputSampleFormat> {
    match (format.wFormatTag as u32, format.wBitsPerSample) {
        (WAVE_FORMAT_IEEE_FLOAT, 32) => Some(OutputSampleFormat::Float32),
        (WAVE_FORMAT_PCM, 16) => Some(OutputSampleFormat::I16),
        (WAVE_FORMAT_PCM, 24) => Some(OutputSampleFormat::I24Packed),
        (WAVE_FORMAT_PCM, 32) => Some(OutputSampleFormat::I32),
        _ => None,
    }
}

fn classify_extensible(format: WAVEFORMATEXTENSIBLE) -> Option<OutputSampleFormat> {
    let sub_format = unsafe { std::ptr::addr_of!(format.SubFormat).read_unaligned() };
    if sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && format.Format.wBitsPerSample == 32 {
        return Some(OutputSampleFormat::Float32);
    }

    if sub_format != KSDATAFORMAT_SUBTYPE_PCM {
        return None;
    }

    match (format.Format.wBitsPerSample, unsafe {
        format.Samples.wValidBitsPerSample
    }) {
        (16, 16) => Some(OutputSampleFormat::I16),
        (24, 24) => Some(OutputSampleFormat::I24Packed),
        (32, 24) => Some(OutputSampleFormat::I24In32),
        (32, 32) => Some(OutputSampleFormat::I32),
        _ => None,
    }
}

fn stereo_f32_waveformatex(sample_rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: 2,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate * 2 * 4,
        nBlockAlign: 2 * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

fn stereo_i16_waveformatex(sample_rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate * 2 * jetmic_protocol::BYTES_PER_SAMPLE as u32,
        nBlockAlign: 2 * jetmic_protocol::BYTES_PER_SAMPLE,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

fn stereo_f32_extensible(sample_rate: u32) -> WAVEFORMATEXTENSIBLE {
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: 2,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * 2 * 4,
            nBlockAlign: 2 * 4,
            wBitsPerSample: 32,
            cbSize: (std::mem::size_of::<WAVEFORMATEXTENSIBLE>()
                - std::mem::size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

fn stereo_i16_extensible(sample_rate: u32) -> WAVEFORMATEXTENSIBLE {
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: 2,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * 2 * jetmic_protocol::BYTES_PER_SAMPLE as u32,
            nBlockAlign: 2 * jetmic_protocol::BYTES_PER_SAMPLE,
            wBitsPerSample: 16,
            cbSize: (std::mem::size_of::<WAVEFORMATEXTENSIBLE>()
                - std::mem::size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 16,
        },
        dwChannelMask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
        SubFormat: KSDATAFORMAT_SUBTYPE_PCM,
    }
}

fn write_silence(
    render_client: &IAudioRenderClient,
    frames: u32,
    format: OutputFormat,
) -> Result<()> {
    let data = unsafe { render_client.GetBuffer(frames)? };
    match format.sample_format {
        OutputSampleFormat::Float32 => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(
                    data.cast::<f32>(),
                    frames as usize * format.channels as usize,
                )
            };
            out.fill(0.0);
        }
        OutputSampleFormat::I16 => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(
                    data.cast::<i16>(),
                    frames as usize * format.channels as usize,
                )
            };
            out.fill(0);
        }
        OutputSampleFormat::I24Packed => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(data, frames as usize * format.channels as usize * 3)
            };
            out.fill(0);
        }
        OutputSampleFormat::I24In32 | OutputSampleFormat::I32 => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(
                    data.cast::<i32>(),
                    frames as usize * format.channels as usize,
                )
            };
            out.fill(0);
        }
    }
    unsafe {
        render_client.ReleaseBuffer(frames, 0)?;
    }
    Ok(())
}

fn write_audio_frames(
    data: *mut u8,
    frames_available: u32,
    format: OutputFormat,
    samples: &mut SampleQueue,
    buffered_packets: &Arc<AtomicUsize>,
    ui_state: &Arc<std::sync::Mutex<crate::app::UiState>>,
) {
    match format.sample_format {
        OutputSampleFormat::Float32 => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(
                    data.cast::<f32>(),
                    frames_available as usize * format.channels as usize,
                )
            };
            for frame in out.chunks_exact_mut(format.channels as usize) {
                let sample = samples
                    .next_sample(buffered_packets, ui_state)
                    .map(i16_to_f32)
                    .unwrap_or(0.0);
                frame.fill(sample);
            }
        }
        OutputSampleFormat::I16 => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(
                    data.cast::<i16>(),
                    frames_available as usize * format.channels as usize,
                )
            };
            for frame in out.chunks_exact_mut(format.channels as usize) {
                frame.fill(samples.next_sample(buffered_packets, ui_state).unwrap_or(0));
            }
        }
        OutputSampleFormat::I24Packed => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(
                    data,
                    frames_available as usize * format.channels as usize * 3,
                )
            };
            for frame in out.chunks_exact_mut(format.channels as usize * 3) {
                let sample = samples.next_sample(buffered_packets, ui_state).unwrap_or(0);
                let encoded = ((sample as i32) << 8).to_le_bytes();
                for channel in frame.chunks_exact_mut(3) {
                    channel.copy_from_slice(&encoded[..3]);
                }
            }
        }
        OutputSampleFormat::I24In32 => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(
                    data.cast::<i32>(),
                    frames_available as usize * format.channels as usize,
                )
            };
            for frame in out.chunks_exact_mut(format.channels as usize) {
                let sample =
                    (samples.next_sample(buffered_packets, ui_state).unwrap_or(0) as i32) << 8;
                frame.fill(sample);
            }
        }
        OutputSampleFormat::I32 => {
            let out = unsafe {
                std::slice::from_raw_parts_mut(
                    data.cast::<i32>(),
                    frames_available as usize * format.channels as usize,
                )
            };
            for frame in out.chunks_exact_mut(format.channels as usize) {
                let sample =
                    (samples.next_sample(buffered_packets, ui_state).unwrap_or(0) as i32) << 16;
                frame.fill(sample);
            }
        }
    }
}

fn i16_to_f32(sample: i16) -> f32 {
    if sample == i16::MIN {
        -1.0
    } else {
        sample as f32 / i16::MAX as f32
    }
}

struct SampleQueue {
    samples: VecDeque<i16>,
    max_samples: usize,
    prebuffer_samples: usize,
    phase: f64,
    step: f64,
    underrun_reported: bool,
    prebuffering: bool,
}

impl SampleQueue {
    fn new(output_sample_rate: u32, render_buffer_frames: u32) -> Self {
        let render_input_frames = (render_buffer_frames as f64
            * jetmic_protocol::SAMPLE_RATE_HZ as f64
            / output_sample_rate as f64)
            .ceil() as usize;
        let prebuffer_samples =
            render_input_frames + jetmic_protocol::SAMPLES_PER_PACKET * TARGET_BUFFER_PACKETS;
        let max_samples = prebuffer_samples + jetmic_protocol::SAMPLES_PER_PACKET * 4;
        log(
            "audio",
            format!(
                "sample queue render_input={} frames max={} frames prebuffer={} frames",
                render_input_frames, max_samples, prebuffer_samples
            ),
        );
        Self {
            samples: VecDeque::with_capacity(max_samples),
            max_samples,
            prebuffer_samples,
            phase: 0.0,
            step: jetmic_protocol::SAMPLE_RATE_HZ as f64 / output_sample_rate as f64,
            underrun_reported: false,
            prebuffering: true,
        }
    }

    fn push_packet(&mut self, packet: Vec<i16>) {
        self.samples.extend(packet);
        while self.samples.len() > self.max_samples {
            self.samples.pop_front();
            self.phase = (self.phase - 1.0).max(0.0);
        }
        if self.samples.len() >= self.prebuffer_samples {
            self.prebuffering = false;
        }
        self.underrun_reported = false;
    }

    fn buffered_packets(&self) -> usize {
        self.samples.len() / jetmic_protocol::SAMPLES_PER_PACKET
    }

    fn next_sample(
        &mut self,
        buffered_packets: &Arc<AtomicUsize>,
        ui_state: &Arc<std::sync::Mutex<crate::app::UiState>>,
    ) -> Option<i16> {
        let index = self.phase.floor() as usize;
        if self.prebuffering {
            return None;
        }
        if index >= self.samples.len() {
            if !self.underrun_reported {
                increment_underruns(ui_state);
                self.underrun_reported = true;
            }
            self.prebuffering = true;
            return None;
        }

        let sample = if index + 1 < self.samples.len() {
            let frac = self.phase - index as f64;
            let a = self.samples[index] as f64;
            let b = self.samples[index + 1] as f64;
            (a + (b - a) * frac).round() as i16
        } else {
            self.samples[index]
        };

        self.phase += self.step;
        let consumed = self.phase.floor() as usize;
        for _ in 0..consumed.min(self.samples.len()) {
            self.samples.pop_front();
        }
        self.phase -= consumed as f64;
        buffered_packets.store(self.buffered_packets(), Ordering::Relaxed);

        Some(sample)
    }
}

fn packet_duration_reference_time(sample_rate: u32) -> i64 {
    REFERENCE_TIME_PER_SECOND * jetmic_protocol::SAMPLES_PER_PACKET as i64 / sample_rate as i64
}

fn reference_time_to_us(value: i64) -> i64 {
    value * 1_000_000 / REFERENCE_TIME_PER_SECOND
}

fn audio_share_mode() -> AudioShareMode {
    let value = std::env::args()
        .find_map(|arg| arg.strip_prefix("--audio-mode=").map(str::to_owned))
        .or_else(|| {
            let mut args = std::env::args();
            while let Some(arg) = args.next() {
                if arg == "--audio-mode" {
                    return args.next();
                }
            }
            None
        })
        .unwrap_or_else(|| "shared".to_owned());

    match value.to_ascii_lowercase().as_str() {
        "exclusive" => AudioShareMode::Exclusive,
        _ => AudioShareMode::Shared,
    }
}

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct StreamGuard(IAudioClient);

impl Drop for StreamGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Stop();
        }
    }
}
