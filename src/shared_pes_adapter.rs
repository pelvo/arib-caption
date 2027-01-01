//! Public compatibility adapter over the workspace's shared PES engine.

use std::collections::VecDeque;

use tuner_codec::pes::{
    PacketizedElementaryStream, PacketizedElementaryStreamAssembler,
    PacketizedElementaryStreamError, parse_packetized_elementary_stream, ticks_to_ms,
    transport_stream_packet_view,
};

/// A reassembled PES packet from one PID.
#[derive(Clone, Debug)]
pub struct PesPacket {
    /// Presentation timestamp in 90 kHz units, if the PES carried one.
    pub pts_90k: Option<u64>,
    /// The PES payload — for caption streams this starts at `data_identifier`,
    /// which is what [`crate::pes::parse`] wants.
    pub payload: Vec<u8>,
}

impl PesPacket {
    /// PTS in milliseconds.
    #[must_use]
    #[inline]
    pub fn pts_ms(&self) -> Option<i64> {
        self.pts_90k
            .and_then(|pts| i64::try_from(ticks_to_ms(pts)).ok())
    }
}

/// Reassembles PES packets for a single PID.
///
/// This preserves `arib-caption`'s original public API while delegating PES
/// parsing and buffering to [`PacketizedElementaryStreamAssembler`].
#[derive(Debug)]
pub struct PesAssembler {
    pid: u16,
    inner: PacketizedElementaryStreamAssembler,
    pending: VecDeque<PesPacket>,
    last_error: Option<PacketizedElementaryStreamError>,
    /// Packets dropped because the continuity counter jumped.
    pub discontinuities: u64,
}

impl PesAssembler {
    /// Creates a PES assembler bound to `pid`.
    #[must_use]
    pub fn new(pid: u16) -> Self {
        Self {
            pid,
            inner: PacketizedElementaryStreamAssembler::new(pid),
            pending: VecDeque::new(),
            last_error: None,
            discontinuities: 0,
        }
    }

    /// Returns the transport PID this assembler listens to.
    #[must_use]
    pub fn pid(&self) -> u16 {
        self.pid
    }

    /// Returns the most recent PES assembly error recorded by [`Self::push`] or [`Self::flush`].
    #[must_use]
    pub fn last_error(&self) -> Option<&PacketizedElementaryStreamError> {
        self.last_error.as_ref()
    }

    /// Push one TS packet. Packets for other PIDs are ignored.
    #[optimize(speed)]
    pub fn push(&mut self, packet: &[u8]) -> Option<PesPacket> {
        let packet = transport_stream_packet_view(packet)?;
        if packet.packet_identifier != self.pid || !packet.has_payload || packet.payload.is_empty()
        {
            return None;
        }

        if self.pending.is_empty() {
            match self.inner.append_view(packet) {
                Ok(completed) => {
                    self.discontinuities = self.inner.continuity_drop_count();
                    let mut iter = completed.into_iter().filter_map(into_public);
                    let first = iter.next();
                    self.pending.extend(iter);
                    return first;
                }
                Err(error) => {
                    std::hint::cold_path();
                    self.last_error = Some(error);
                    self.discontinuities = self.inner.continuity_drop_count();
                    return None;
                }
            }
        }

        match self.inner.append_view(packet) {
            Ok(completed) => {
                self.pending
                    .extend(completed.into_iter().filter_map(into_public));
            }
            Err(error) => {
                std::hint::cold_path();
                self.last_error = Some(error);
            }
        }
        self.discontinuities = self.inner.continuity_drop_count();
        self.pending.pop_front()
    }

    /// Finish the PES currently under assembly, if any.
    pub fn flush(&mut self) -> Option<PesPacket> {
        self.queue_flushed();
        self.pending.pop_front()
    }

    fn queue_flushed(&mut self) {
        match self.inner.flush() {
            Ok(Some(completed)) => {
                if let Some(packet) = into_public(completed) {
                    self.pending.push_back(packet);
                }
            }
            Ok(None) => {}
            Err(error) => {
                self.last_error = Some(error);
            }
        }
    }
}

#[inline]
fn into_public(packet: PacketizedElementaryStream) -> Option<PesPacket> {
    matches!(packet.stream_identifier, 0xBD | 0xBF).then_some(PesPacket {
        pts_90k: packet.presentation_timestamp_90khz,
        payload: packet.elementary_bytes,
    })
}

/// The presentation timestamp of an audio or video PES unit start, in
/// milliseconds.
#[must_use]
#[inline]
#[optimize(speed)]
pub fn pes_pts_ms(packet: &[u8]) -> Option<i64> {
    let packet = transport_stream_packet_view(packet)?;
    if packet.transport_error_indicator
        || packet.scrambling_control != 0
        || !packet.payload_unit_start_indicator
    {
        return None;
    }
    let parsed = parse_packetized_elementary_stream(packet.payload).ok()?;
    if !(0xC0..=0xEF).contains(&parsed.stream_identifier) {
        return None;
    }
    parsed
        .presentation_timestamp_90khz
        .and_then(|pts| i64::try_from(ticks_to_ms(pts)).ok())
}
