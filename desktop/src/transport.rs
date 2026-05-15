use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusb::{DeviceHandle, Direction, GlobalContext, Recipient, RequestType, request_type};

const GOOGLE_VENDOR_ID: u16 = 0x18d1;
const ACCESSORY_PRODUCT_IDS: &[u16] = &[0x2d00, 0x2d01, 0x2d04, 0x2d05];
const AOA_GET_PROTOCOL: u8 = 51;
const AOA_SEND_STRING: u8 = 52;
const AOA_START: u8 = 53;
const READ_TIMEOUT: Duration = Duration::from_millis(25);

pub struct AoaReceiver {
    handle: DeviceHandle<GlobalContext>,
    read_endpoint: u8,
}

impl AoaReceiver {
    pub fn open() -> Result<Self> {
        if let Some(receiver) = Self::open_existing_accessory()? {
            return Ok(receiver);
        }

        Self::switch_first_android_device_to_accessory()?;
        std::thread::sleep(Duration::from_millis(900));

        Self::open_existing_accessory()?.context("Android device did not re-enumerate as AOA")
    }

    pub fn read_packet(&mut self, buffer: &mut [u8]) -> Result<usize> {
        loop {
            match self
                .handle
                .read_bulk(self.read_endpoint, buffer, READ_TIMEOUT)
            {
                Ok(read) => return Ok(read),
                Err(rusb::Error::Timeout) => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }

    fn open_existing_accessory() -> Result<Option<Self>> {
        for device in rusb::devices()?.iter() {
            let descriptor = device.device_descriptor()?;
            if descriptor.vendor_id() != GOOGLE_VENDOR_ID
                || !ACCESSORY_PRODUCT_IDS.contains(&descriptor.product_id())
            {
                continue;
            }

            let handle = device.open()?;
            handle.claim_interface(0)?;
            let config = device.active_config_descriptor()?;
            let interface = config
                .interfaces()
                .next()
                .context("AOA device has no interface")?;
            let descriptor = interface
                .descriptors()
                .next()
                .context("AOA interface has no descriptor")?;
            let read_endpoint = descriptor
                .endpoint_descriptors()
                .find(|endpoint| endpoint.direction() == Direction::In)
                .map(|endpoint| endpoint.address())
                .context("AOA interface has no bulk IN endpoint")?;

            return Ok(Some(Self {
                handle,
                read_endpoint,
            }));
        }

        Ok(None)
    }

    fn switch_first_android_device_to_accessory() -> Result<()> {
        for device in rusb::devices()?.iter() {
            let descriptor = device.device_descriptor()?;
            if descriptor.vendor_id() == GOOGLE_VENDOR_ID
                && ACCESSORY_PRODUCT_IDS.contains(&descriptor.product_id())
            {
                continue;
            }

            let handle = match device.open() {
                Ok(handle) => handle,
                Err(_) => continue,
            };

            let mut protocol = [0_u8; 2];
            let in_request_type =
                request_type(Direction::In, RequestType::Vendor, Recipient::Device);
            if handle
                .read_control(
                    in_request_type,
                    AOA_GET_PROTOCOL,
                    0,
                    0,
                    &mut protocol,
                    Duration::from_millis(200),
                )
                .is_err()
            {
                continue;
            }

            Self::send_accessory_string(&handle, 0, "Print Mint AI")?;
            Self::send_accessory_string(&handle, 1, "JetMic")?;
            Self::send_accessory_string(&handle, 2, "Low-latency USB microphone bridge")?;
            Self::send_accessory_string(&handle, 3, "0.1.0")?;
            Self::send_accessory_string(&handle, 4, "https://github.com/print-mint-ai/JetMic")?;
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
            return Ok(());
        }

        bail!("no Android device supporting AOA was found")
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
