use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusb::{DeviceHandle, Direction, GlobalContext, Recipient, RequestType, request_type};

use crate::diagnostics::log;

const GOOGLE_VENDOR_ID: u16 = 0x18d1;
const ACCESSORY_PRODUCT_IDS: &[u16] = &[0x2d00, 0x2d01, 0x2d04, 0x2d05];
const AOA_ACCESSORY_INTERFACE: u8 = 0;
const AOA_GET_PROTOCOL: u8 = 51;
const AOA_SEND_STRING: u8 = 52;
const AOA_START: u8 = 53;
const READ_TIMEOUT: Duration = Duration::from_millis(25);

pub struct AoaReceiver {
    handle: DeviceHandle<GlobalContext>,
    read_endpoint: u8,
}

pub fn probe_usb() -> Result<()> {
    log("usb", "starting full USB probe");
    let mut saw_any = false;
    for device in rusb::devices()?.iter() {
        let descriptor = device.device_descriptor()?;
        saw_any = true;

        println!(
            "USB {:04x}:{:04x} class={:02x} subclass={:02x} protocol={:02x}",
            descriptor.vendor_id(),
            descriptor.product_id(),
            descriptor.class_code(),
            descriptor.sub_class_code(),
            descriptor.protocol_code(),
        );
        log(
            "usb",
            format!(
                "probe device {:04x}:{:04x} class={:02x} subclass={:02x} protocol={:02x}",
                descriptor.vendor_id(),
                descriptor.product_id(),
                descriptor.class_code(),
                descriptor.sub_class_code(),
                descriptor.protocol_code(),
            ),
        );

        let handle = match device.open() {
            Ok(handle) => {
                log(
                    "usb",
                    format!(
                        "opened {:04x}:{:04x}",
                        descriptor.vendor_id(),
                        descriptor.product_id()
                    ),
                );
                handle
            }
            Err(err) => {
                println!("  open: {err}");
                log(
                    "usb",
                    format!(
                        "open failed {:04x}:{:04x}: {err}",
                        descriptor.vendor_id(),
                        descriptor.product_id()
                    ),
                );
                if descriptor.vendor_id() == GOOGLE_VENDOR_ID
                    && ACCESSORY_PRODUCT_IDS.contains(&descriptor.product_id())
                    && matches!(err, rusb::Error::Access)
                {
                    println!(
                        "  hint: install WinUSB/libusbK for USB\\VID_18D1&PID_{:04X}&MI_00; MI_01 is the ADB interface",
                        descriptor.product_id()
                    );
                }
                continue;
            }
        };

        let mut protocol = [0_u8; 2];
        let in_request_type = request_type(Direction::In, RequestType::Vendor, Recipient::Device);
        match handle.read_control(
            in_request_type,
            AOA_GET_PROTOCOL,
            0,
            0,
            &mut protocol,
            Duration::from_millis(500),
        ) {
            Ok(2) => {
                let version = u16::from_le_bytes(protocol);
                println!("  AOA GET_PROTOCOL: version {version}");
                log(
                    "usb",
                    format!(
                        "AOA GET_PROTOCOL ok {:04x}:{:04x}: version {version}",
                        descriptor.vendor_id(),
                        descriptor.product_id()
                    ),
                );
            }
            Ok(read) => {
                println!("  AOA GET_PROTOCOL: short response {read} bytes");
                log(
                    "usb",
                    format!(
                        "AOA GET_PROTOCOL short {:04x}:{:04x}: {read} bytes",
                        descriptor.vendor_id(),
                        descriptor.product_id()
                    ),
                );
            }
            Err(err) => {
                println!("  AOA GET_PROTOCOL: {err}");
                log(
                    "usb",
                    format!(
                        "AOA GET_PROTOCOL failed {:04x}:{:04x}: {err}",
                        descriptor.vendor_id(),
                        descriptor.product_id()
                    ),
                );
            }
        }
    }

    if !saw_any {
        println!("No USB devices visible to libusb");
    }

    Ok(())
}

impl AoaReceiver {
    pub fn open() -> Result<Self> {
        log("usb", "opening AOA receiver");
        if let Some(receiver) = Self::open_existing_accessory()? {
            log("usb", "existing AOA accessory opened");
            return Ok(receiver);
        }

        log(
            "usb",
            "no existing AOA accessory; switching first Android device",
        );
        Self::switch_first_android_device_to_accessory()?;
        std::thread::sleep(Duration::from_millis(900));

        let receiver = Self::open_existing_accessory()?
            .context("Android device did not re-enumerate as AOA")?;
        log("usb", "AOA accessory opened after re-enumeration");
        Ok(receiver)
    }

    pub fn read_packet(&mut self, buffer: &mut [u8]) -> Result<usize> {
        loop {
            match self
                .handle
                .read_bulk(self.read_endpoint, buffer, READ_TIMEOUT)
            {
                Ok(read) => return Ok(read),
                Err(rusb::Error::Timeout) => continue,
                Err(err) => {
                    log("usb", format!("bulk read failed: {err}"));
                    return Err(err.into());
                }
            }
        }
    }

    fn open_existing_accessory() -> Result<Option<Self>> {
        for device in rusb::devices()?.iter() {
            let descriptor = device.device_descriptor()?;
            if descriptor.vendor_id() != GOOGLE_VENDOR_ID
                || !ACCESSORY_PRODUCT_IDS.contains(&descriptor.product_id())
            {
                log(
                    "usb",
                    format!(
                        "skip non-AOA device {:04x}:{:04x}",
                        descriptor.vendor_id(),
                        descriptor.product_id()
                    ),
                );
                continue;
            }

            log(
                "usb",
                format!(
                    "found AOA device {:04x}:{:04x}; opening",
                    descriptor.vendor_id(),
                    descriptor.product_id()
                ),
            );
            let handle = device.open().with_context(|| {
                format!(
                    "AOA device {:04x}:{:04x} is present, but JetMic cannot open it. On Windows, bind USB\\VID_18D1&PID_{:04X}&MI_00 to WinUSB/libusbK; MI_01 is ADB and is not the audio interface.",
                    descriptor.vendor_id(),
                    descriptor.product_id(),
                    descriptor.product_id()
                )
            })?;
            log("usb", "AOA device opened; claiming interface 0");
            handle.claim_interface(AOA_ACCESSORY_INTERFACE).with_context(|| {
                format!(
                    "AOA device {:04x}:{:04x} opened, but JetMic cannot claim interface 0. Reinstall WinUSB/libusbK for USB\\VID_18D1&PID_{:04X}&MI_00.",
                    descriptor.vendor_id(),
                    descriptor.product_id(),
                    descriptor.product_id()
                )
            })?;
            let config = device.active_config_descriptor()?;
            log(
                "usb",
                format!(
                    "AOA active config has {} interfaces",
                    config.interfaces().count()
                ),
            );
            let interface = config
                .interfaces()
                .find(|interface| interface.number() == AOA_ACCESSORY_INTERFACE)
                .context("AOA device has no interface 0")?;
            let descriptor = interface
                .descriptors()
                .next()
                .context("AOA interface has no descriptor")?;
            let read_endpoint = descriptor
                .endpoint_descriptors()
                .find(|endpoint| endpoint.direction() == Direction::In)
                .map(|endpoint| endpoint.address())
                .context("AOA interface has no bulk IN endpoint")?;
            log(
                "usb",
                format!("AOA interface 0 claimed; bulk IN endpoint=0x{read_endpoint:02x}"),
            );

            return Ok(Some(Self {
                handle,
                read_endpoint,
            }));
        }

        Ok(None)
    }

    fn switch_first_android_device_to_accessory() -> Result<()> {
        let mut saw_android_access_denied = false;

        for device in rusb::devices()?.iter() {
            let descriptor = device.device_descriptor()?;
            if descriptor.vendor_id() == GOOGLE_VENDOR_ID
                && ACCESSORY_PRODUCT_IDS.contains(&descriptor.product_id())
            {
                log(
                    "usb",
                    format!(
                        "skip already-accessory device {:04x}:{:04x}",
                        descriptor.vendor_id(),
                        descriptor.product_id()
                    ),
                );
                continue;
            }

            let handle = match device.open() {
                Ok(handle) => {
                    log(
                        "usb",
                        format!(
                            "testing device for AOA {:04x}:{:04x}",
                            descriptor.vendor_id(),
                            descriptor.product_id()
                        ),
                    );
                    handle
                }
                Err(rusb::Error::Access) if descriptor.vendor_id() == GOOGLE_VENDOR_ID => {
                    log(
                        "usb",
                        format!(
                            "access denied opening Android candidate {:04x}:{:04x}",
                            descriptor.vendor_id(),
                            descriptor.product_id()
                        ),
                    );
                    saw_android_access_denied = true;
                    continue;
                }
                Err(err) => {
                    log(
                        "usb",
                        format!(
                            "open failed for candidate {:04x}:{:04x}: {err}",
                            descriptor.vendor_id(),
                            descriptor.product_id()
                        ),
                    );
                    continue;
                }
            };

            let mut protocol = [0_u8; 2];
            let in_request_type =
                request_type(Direction::In, RequestType::Vendor, Recipient::Device);
            match handle.read_control(
                in_request_type,
                AOA_GET_PROTOCOL,
                0,
                0,
                &mut protocol,
                Duration::from_millis(200),
            ) {
                Ok(2) => {
                    let version = u16::from_le_bytes(protocol);
                    log(
                        "usb",
                        format!(
                            "AOA GET_PROTOCOL candidate {:04x}:{:04x}: version {version}",
                            descriptor.vendor_id(),
                            descriptor.product_id()
                        ),
                    );
                }
                Ok(read) => {
                    log(
                        "usb",
                        format!(
                            "AOA GET_PROTOCOL candidate {:04x}:{:04x}: short {read} bytes",
                            descriptor.vendor_id(),
                            descriptor.product_id()
                        ),
                    );
                    continue;
                }
                Err(err) => {
                    log(
                        "usb",
                        format!(
                            "AOA GET_PROTOCOL candidate {:04x}:{:04x} failed: {err}",
                            descriptor.vendor_id(),
                            descriptor.product_id()
                        ),
                    );
                    continue;
                }
            }

            log("usb", "sending AOA identity strings");
            Self::send_accessory_string(&handle, 0, "makargravanov")?;
            Self::send_accessory_string(&handle, 1, "JetMic")?;
            Self::send_accessory_string(&handle, 2, "Low-latency USB microphone bridge")?;
            Self::send_accessory_string(&handle, 3, "0.1.0")?;
            Self::send_accessory_string(&handle, 4, "https://github.com/makargravanov/JetMic")?;
            Self::send_accessory_string(&handle, 5, "jetmic-0001")?;

            let out_request_type =
                request_type(Direction::Out, RequestType::Vendor, Recipient::Device);
            handle.write_control(
                out_request_type,
                AOA_START,
                0,
                0,
                &[],
                Duration::from_millis(200),
            )?;
            log("usb", "AOA START sent; waiting for re-enumeration");
            return Ok(());
        }

        if saw_android_access_denied {
            bail!(
                "Android USB device was found, but libusb access was denied. On Windows this usually means the phone is bound to the ADB/MTP driver instead of WinUSB, so JetMic cannot send the AOA control request."
            )
        } else {
            bail!("no Android device supporting AOA was found")
        }
    }

    fn send_accessory_string(
        handle: &DeviceHandle<GlobalContext>,
        index: u16,
        value: &str,
    ) -> Result<()> {
        let request_type = request_type(Direction::Out, RequestType::Vendor, Recipient::Device);
        handle.write_control(
            request_type,
            AOA_SEND_STRING,
            0,
            index,
            value.as_bytes(),
            Duration::from_millis(200),
        )?;
        Ok(())
    }
}
