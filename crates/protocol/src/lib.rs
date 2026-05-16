pub const MAGIC: [u8; 4] = *b"JMIC";
pub const VERSION: u8 = 1;
pub const SAMPLE_RATE_HZ: u32 = 48_000;
pub const CHANNELS: u16 = 1;
pub const BYTES_PER_SAMPLE: u16 = 2;
pub const FRAME_DURATION_US: u32 = 2_000;
pub const SAMPLES_PER_PACKET: usize = 96;
pub const PCM_BYTES_PER_PACKET: usize = SAMPLES_PER_PACKET * BYTES_PER_SAMPLE as usize;
pub const HEADER_LEN: usize = 28;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PacketKind {
    Hello = 1,
    Start = 2,
    Stop = 3,
    Audio = 4,
    Stats = 5,
}

impl TryFrom<u8> for PacketKind {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Hello),
            2 => Ok(Self::Start),
            3 => Ok(Self::Stop),
            4 => Ok(Self::Audio),
            5 => Ok(Self::Stats),
            _ => Err(ProtocolError::UnknownKind(value)),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Packet {
    pub kind: PacketKind,
    pub sequence: u64,
    pub monotonic_timestamp_us: u64,
    pub payload: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StreamStats {
    pub packets_seen: u64,
    pub packets_lost: u64,
    pub timestamp_regressions: u64,
}

impl StreamStats {
    pub fn observe(&mut self, previous: Option<&Packet>, current: &Packet) {
        self.packets_seen += 1;

        if let Some(previous) = previous {
            let expected = previous.sequence.wrapping_add(1);
            if current.sequence != expected {
                if current.sequence > expected {
                    self.packets_lost += current.sequence - expected;
                }
            }

            if current.monotonic_timestamp_us < previous.monotonic_timestamp_us {
                self.timestamp_regressions += 1;
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum ProtocolError {
    #[error("packet is shorter than the JetMic header")]
    ShortPacket,
    #[error("invalid magic")]
    InvalidMagic,
    #[error("unsupported protocol version {0}")]
    UnsupportedVersion(u8),
    #[error("unknown packet kind {0}")]
    UnknownKind(u8),
    #[error("declared payload length does not match packet size")]
    PayloadLengthMismatch,
    #[error("payload is too large for the JetMic packet header")]
    PayloadTooLarge,
}

pub fn encode(packet: &Packet) -> Result<Vec<u8>, ProtocolError> {
    let mut out = Vec::with_capacity(HEADER_LEN + packet.payload.len());
    encode_into(packet, &mut out)?;
    Ok(out)
}

pub fn encode_into(packet: &Packet, out: &mut Vec<u8>) -> Result<(), ProtocolError> {
    encode_parts_into(
        packet.kind,
        packet.sequence,
        packet.monotonic_timestamp_us,
        &packet.payload,
        out,
    )
}

pub fn encode_parts_into(
    kind: PacketKind,
    sequence: u64,
    monotonic_timestamp_us: u64,
    payload: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolError> {
    let payload_len: u32 = payload
        .len()
        .try_into()
        .map_err(|_| ProtocolError::PayloadTooLarge)?;

    out.clear();
    out.reserve(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.push(VERSION);
    out.push(kind as u8);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&monotonic_timestamp_us.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

pub fn decode(bytes: &[u8]) -> Result<Packet, ProtocolError> {
    if bytes.len() < HEADER_LEN {
        return Err(ProtocolError::ShortPacket);
    }

    if bytes[0..4] != MAGIC {
        return Err(ProtocolError::InvalidMagic);
    }

    if bytes[4] != VERSION {
        return Err(ProtocolError::UnsupportedVersion(bytes[4]));
    }

    let payload_len = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
    if bytes.len() != HEADER_LEN + payload_len {
        return Err(ProtocolError::PayloadLengthMismatch);
    }

    Ok(Packet {
        kind: PacketKind::try_from(bytes[5])?,
        sequence: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
        monotonic_timestamp_us: u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
        payload: bytes[HEADER_LEN..].to_vec(),
    })
}

pub fn declared_packet_len(bytes: &[u8]) -> Result<usize, ProtocolError> {
    if bytes.len() < HEADER_LEN {
        return Err(ProtocolError::ShortPacket);
    }

    if bytes[0..4] != MAGIC {
        return Err(ProtocolError::InvalidMagic);
    }

    if bytes[4] != VERSION {
        return Err(ProtocolError::UnsupportedVersion(bytes[4]));
    }

    let payload_len = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
    Ok(HEADER_LEN + payload_len)
}

pub fn hello_payload() -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.extend_from_slice(&SAMPLE_RATE_HZ.to_le_bytes());
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&BYTES_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(&FRAME_DURATION_US.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_roundtrips() {
        let packet = Packet {
            kind: PacketKind::Audio,
            sequence: 42,
            monotonic_timestamp_us: 1_234_567,
            payload: vec![1, 2, 3, 4],
        };

        let encoded = encode(&packet).unwrap();
        assert_eq!(decode(&encoded).unwrap(), packet);
    }

    #[test]
    fn detects_sequence_gaps() {
        let first = Packet {
            kind: PacketKind::Audio,
            sequence: 10,
            monotonic_timestamp_us: 100,
            payload: vec![],
        };
        let second = Packet {
            sequence: 13,
            monotonic_timestamp_us: 200,
            ..first.clone()
        };

        let mut stats = StreamStats::default();
        stats.observe(None, &first);
        stats.observe(Some(&first), &second);

        assert_eq!(stats.packets_seen, 2);
        assert_eq!(stats.packets_lost, 2);
    }

    #[test]
    fn detects_timestamp_regressions() {
        let first = Packet {
            kind: PacketKind::Audio,
            sequence: 1,
            monotonic_timestamp_us: 200,
            payload: vec![],
        };
        let second = Packet {
            sequence: 2,
            monotonic_timestamp_us: 100,
            ..first.clone()
        };

        let mut stats = StreamStats::default();
        stats.observe(None, &first);
        stats.observe(Some(&first), &second);

        assert_eq!(stats.timestamp_regressions, 1);
    }
}
