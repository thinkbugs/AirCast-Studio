//! The timing authority an AirPlay 2 mirroring session runs on.
//!
//! A control SETUP that says `timingProtocol: PTP` is a promise: the receiver
//! locks its presentation clock to the sender's grandmaster and schedules every
//! picture on the timeline the sender names. A sender that promises PTP and then
//! emits no timing packets leaves the receiver with a clock it can never sync to
//! — the session negotiates, the data port accepts frames, and the screen stays
//! black.
//!
//! This is the sender's half of 802.1AS: Announce and Sync/Follow_Up out of UDP
//! 319/320, plus answers to whatever the receiver sends back. The message-type
//! values, the flag words, the TLV layout and the 1 s / 125 ms cadence are the
//! ones working senders put on the wire.

use anyhow::{Context, Result};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One presentation clock, shared by the timing packets and the frame stamps.
///
/// Both derive from the same instant, which is the whole point: a frame whose
/// timestamp is not on the clock the receiver just saw in a Sync is a frame the
/// receiver schedules in the wrong place — usually far enough ahead that it
/// never paints.
///
/// The clock exists before the session does, because binding the timing ports
/// has to come first: naming PTP in a control SETUP is a promise, and the ports
/// are the part of the promise the operating system can refuse. The anchor — the
/// value of the receiver's clock at the instant that SETUP landed — is only
/// known once the reply is in, so until `set_anchor` the clock has no media time
/// to name and the timing packets carry zero.
#[derive(Debug)]
pub struct MediaClock {
    anchor: Mutex<Option<Anchor>>,
}

#[derive(Debug, Clone, Copy)]
struct Anchor {
    /// Milliseconds on the receiver's clock at `at`, in its own domain.
    ms: u64,
    /// Our clock at that same instant.
    at: Instant,
}

impl MediaClock {
    /// A clock nothing has anchored yet.
    pub fn new() -> Self {
        Self {
            anchor: Mutex::new(None),
        }
    }

    /// A clock anchored now at the value the receiver named — the shape a caller
    /// that already holds the SETUP reply uses.
    pub fn anchored(anchor_ms: u64) -> Self {
        let clock = Self::new();
        clock.set_anchor(anchor_ms);
        clock
    }

    /// Anchor the clock on the receiver's clock as of this instant. A receiver
    /// that named no clock leaves it where it was: an unanchored session has no
    /// media timeline, and stamps fall back to the caller's own clock.
    pub fn set_anchor(&self, anchor_ms: u64) {
        if anchor_ms == 0 {
            return;
        }
        *self.anchor.lock().unwrap() = Some(Anchor {
            ms: anchor_ms,
            at: Instant::now(),
        });
    }

    /// Milliseconds on this clock right now, or `None` while unanchored.
    fn elapsed_ms(&self) -> Option<u64> {
        let anchor = *self.anchor.lock().unwrap();
        anchor.map(|anchor| anchor.ms + anchor.at.elapsed().as_millis() as u64)
    }

    /// The same instant as a 32.32 fixed-point value — what a frame header and a
    /// PTP timestamp field both carry. Zero while unanchored, which is what a
    /// master that has not been given the media timeline puts on the wire.
    pub fn fixed(&self) -> u64 {
        compact_ms(self.elapsed_ms().unwrap_or(0))
    }

    /// `X-Apple-RequestReceivedTimestamp` plus the time since: the value a
    /// receiver expects when it anchored the session on its own clock. A frame
    /// stamped on a different clock is unreadable, so the caller's wall-clock
    /// value stands in when the session never got one.
    pub fn frame_stamp(&self, fallback: u64) -> u64 {
        match self.elapsed_ms() {
            Some(ms) => compact_ms(ms),
            None => fallback,
        }
    }

    /// The clock as seconds and nanoseconds, which is how a PTP timestamp field
    /// is written.
    pub fn nanoseconds(&self) -> u64 {
        let value = self.fixed();
        let seconds = value >> 32;
        let fraction = value & 0xFFFF_FFFF;
        seconds * 1_000_000_000 + ((fraction * 1_000_000_000) >> 32)
    }
}

impl Default for MediaClock {
    fn default() -> Self {
        Self::new()
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Milliseconds since the NTP epoch (1900), which is the clock an NTP session's
/// frame stamps are read against.
pub fn ntp_epoch_ms() -> u64 {
    unix_ms() + 2_208_988_800_000
}

/// Milliseconds to 32.32 fixed point: whole seconds in the high word, the
/// fraction scaled by 2^32/1000 in the low one.
pub fn compact_ms(milliseconds: u64) -> u64 {
    (milliseconds / 1000) << 32 | ((milliseconds % 1000) << 32) / 1000
}

/// The clock identity a gPTP grandmaster announces.
///
/// It is the sender's MAC in EUI-64 form — with the universal/local bit flipped
/// and `ff:fe` spliced into the middle — so every timing packet and every frame
/// header name the same clock.
pub fn clock_id_from_device_id(device_id: &str) -> u64 {
    let mac: Vec<u8> = device_id
        .split(':')
        .filter_map(|part| u8::from_str_radix(part, 16).ok())
        .collect();
    if mac.len() != 6 {
        return 0;
    }
    u64::from_be_bytes([
        mac[0] ^ 0x02,
        mac[1],
        mac[2],
        0xff,
        0xfe,
        mac[3],
        mac[4],
        mac[5],
    ])
}

/// A locally administered, unicast MAC-style address, as every AirPlay sender
/// invents for itself per session. Receivers key sessions and pairings on it.
pub fn random_device_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[0] = (bytes[0] | 0x02) & 0xfe;
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

const EVENT_PORT: u16 = 319;
const GENERAL_PORT: u16 = 320;
/// 802.1AS wants a 125 ms Sync; a slower cadence leaves the receiver's servo
/// with nothing to lock to.
const SYNC_PERIOD: Duration = Duration::from_millis(125);
const ANNOUNCE_PERIOD: Duration = Duration::from_secs(1);

/// A gPTP grandmaster for one receiver, unicast.
#[derive(Debug)]
pub struct PtpMaster {
    running: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl PtpMaster {
    /// Binds the two timing ports on `local` and starts announcing.
    ///
    /// Binding is done here, not in the thread, so a receiver or an operating
    /// system that refuses the ports fails before the session commits to PTP —
    /// the caller then negotiates the session on the receiver's own clock
    /// instead.
    pub fn start(
        local: Ipv4Addr,
        remote: Ipv4Addr,
        clock_id: u64,
        media: Arc<MediaClock>,
    ) -> Result<Self> {
        let event = UdpSocket::bind((IpAddr::V4(local), EVENT_PORT))
            .with_context(|| format!("the PTP event port {EVENT_PORT} is not available on {local}"))?;
        let general = UdpSocket::bind((IpAddr::V4(local), GENERAL_PORT))
            .with_context(|| format!("the PTP general port {GENERAL_PORT} is not available on {local}"))?;
        event
            .set_read_timeout(Some(Duration::from_millis(25)))
            .context("PTP event socket read timeout")?;
        general
            .set_read_timeout(Some(Duration::from_millis(25)))
            .context("PTP general socket read timeout")?;
        let running = Arc::new(AtomicBool::new(true));
        let worker_running = running.clone();
        let worker = std::thread::Builder::new()
            .name("airplay-ptp".to_string())
            .spawn(move || {
                run(
                    event,
                    general,
                    SocketAddr::new(IpAddr::V4(remote), EVENT_PORT),
                    SocketAddr::new(IpAddr::V4(remote), GENERAL_PORT),
                    clock_id,
                    &media,
                    &worker_running,
                );
            })
            .context("PTP sender thread")?;
        tracing::info!("gPTP grandmaster up on {local}: clock id {clock_id:#018x}, syncing to {remote}");
        Ok(Self {
            running,
            worker: Some(worker),
        })
    }
}

impl Drop for PtpMaster {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            // The loop only waits 25 ms at a time, so this returns promptly; a
            // receiver that never reads a datagram will not make it hang.
            let _ = worker.join();
        }
    }
}

fn run(
    event: UdpSocket,
    general: UdpSocket,
    event_target: SocketAddr,
    general_target: SocketAddr,
    clock_id: u64,
    media: &MediaClock,
    running: &AtomicBool,
) {
    let mut announce_sequence = 1u16;
    let mut sync_sequence = 1u16;
    let mut next_announce = Instant::now();
    let mut next_sync = Instant::now();
    let mut inbound = [0u8; 1024];
    let mut announced = false;

    while running.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= next_sync {
            send_sync(&event, &general, event_target, general_target, clock_id, media, &mut sync_sequence);
            next_sync += SYNC_PERIOD;
        }
        if now >= next_announce {
            let packet = announce(clock_id, announce_sequence);
            announce_sequence = announce_sequence.wrapping_add(1);
            next_announce += ANNOUNCE_PERIOD;
            let _ = general.send_to(&packet, general_target);
            if !announced {
                announced = true;
                tracing::debug!("sent the first gPTP Announce to {general_target}");
            }
        }
        // The receiver answers the grandmaster it accepted: a Delay_Req or a
        // Pdelay_Req on the event port is the proof that our Announce landed.
        match event.recv_from(&mut inbound) {
            Ok((len, from)) if len >= 34 => {
                handle_event(&event, &general, general_target, clock_id, media, &inbound[..len], from);
            }
            Err(ref error) if would_block(error) => {}
            Ok(_) => {}
            Err(error) => {
                tracing::debug!("PTP event socket stopped: {error}");
                return;
            }
        }
        match general.recv_from(&mut inbound) {
            Ok((len, from)) if len >= 34 => {
                handle_general(&general, clock_id, &inbound[..len], from);
            }
            Err(ref error) if would_block(error) => {}
            Ok(_) => {}
            Err(error) => {
                tracing::debug!("PTP general socket stopped: {error}");
                return;
            }
        }
    }
}

fn would_block(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// One PTP common header.
///
/// `transportSpecific` 1 in the high nibble of the first byte is what marks the
/// profile as 802.1AS rather than plain IEEE 1588, and the port identity
/// `0x8005` is what Apple's own senders put there.
fn header(
    buffer: &mut [u8],
    message_type: u8,
    flags: u16,
    clock_id: u64,
    sequence: u16,
    control: u8,
    log_interval: i8,
) {
    let length = buffer.len() as u16;
    buffer.fill(0);
    buffer[0] = 0x10 | (message_type & 0x0f);
    buffer[1] = 0x02;
    buffer[2..4].copy_from_slice(&length.to_be_bytes());
    buffer[6..8].copy_from_slice(&flags.to_be_bytes());
    buffer[20..28].copy_from_slice(&clock_id.to_be_bytes());
    buffer[28..30].copy_from_slice(&0x8005u16.to_be_bytes());
    buffer[30..32].copy_from_slice(&sequence.to_be_bytes());
    buffer[32] = control;
    buffer[33] = log_interval as u8;
}

/// Writes a PTP timestamp: 6 bytes of seconds then 4 of nanoseconds.
fn timestamp(buffer: &mut [u8], at: usize, nanoseconds: u64) {
    let seconds = nanoseconds / 1_000_000_000;
    let rest = (nanoseconds % 1_000_000_000) as u32;
    buffer[at..at + 2].copy_from_slice(&((seconds >> 32) as u16).to_be_bytes());
    buffer[at + 2..at + 6].copy_from_slice(&(seconds as u32).to_be_bytes());
    buffer[at + 6..at + 10].copy_from_slice(&rest.to_be_bytes());
}

fn announce(clock_id: u64, sequence: u16) -> Vec<u8> {
    let mut packet = vec![0u8; 76];
    header(&mut packet, 0x0b, 0x0408, clock_id, sequence, 0, 0);
    let body = 34;
    packet[body + 13] = 128; // priority1
    packet[body + 14] = 6; // GPS-locked clock class
    packet[body + 15] = 0x21; // 100 ns accuracy
    packet[body + 16..body + 18].copy_from_slice(&0x436au16.to_be_bytes()); // clock variant
    packet[body + 18] = 128; // priority2
    packet[body + 19..body + 27].copy_from_slice(&clock_id.to_be_bytes());
    packet[body + 29] = 0x20; // GPS time source
    // PATH_TRACE, so a receiver that counts hops sees only this clock.
    packet[body + 30..body + 32].copy_from_slice(&0x0008u16.to_be_bytes());
    packet[body + 32..body + 34].copy_from_slice(&0x0008u16.to_be_bytes());
    packet[body + 34..body + 42].copy_from_slice(&clock_id.to_be_bytes());
    packet
}

fn send_sync(
    event: &UdpSocket,
    general: &UdpSocket,
    event_target: SocketAddr,
    general_target: SocketAddr,
    clock_id: u64,
    media: &MediaClock,
    sequence: &mut u16,
) {
    let mut sync = vec![0u8; 44];
    header(&mut sync, 0x00, 0x0608, clock_id, *sequence, 0, -3);
    let _ = event.send_to(&sync, event_target);

    // gPTP Sync is two-step: the timestamp the receiver locks to is carried by
    // the Follow_Up that names the same sequence.
    let mut follow_up = vec![0u8; 96];
    header(&mut follow_up, 0x08, 0x0408, clock_id, *sequence, 0, -3);
    timestamp(&mut follow_up, 34, media.nanoseconds());
    // 802.1AS Follow_Up information TLV.
    follow_up[44..46].copy_from_slice(&0x0003u16.to_be_bytes());
    follow_up[46..48].copy_from_slice(&0x001cu16.to_be_bytes());
    follow_up[48] = 0x00;
    follow_up[49] = 0x80;
    follow_up[50] = 0xc2;
    follow_up[53] = 0x01;
    // Apple's organization-specific TLV (OUI 00:0d:93) naming the clock id.
    follow_up[76..78].copy_from_slice(&0x0003u16.to_be_bytes());
    follow_up[78..80].copy_from_slice(&0x0010u16.to_be_bytes());
    follow_up[80] = 0x00;
    follow_up[81] = 0x0d;
    follow_up[82] = 0x93;
    follow_up[85] = 0x04;
    follow_up[86..94].copy_from_slice(&clock_id.to_be_bytes());
    let _ = general.send_to(&follow_up, general_target);

    *sequence = sequence.wrapping_add(1);
}

/// The reply to a Delay_Req: the time this clock saw the request.
fn delay_response(clock_id: u64, media: &MediaClock, request: &[u8]) -> Vec<u8> {
    let mut response = vec![0u8; 54];
    let sequence = u16::from_be_bytes([request[30], request[31]]);
    header(&mut response, 0x09, 0x0608, clock_id, sequence, 0, -3);
    timestamp(&mut response, 34, media.nanoseconds());
    response[44..54].copy_from_slice(&request[20..30]);
    response
}

/// Pdelay is a two-packet answer on both ports.
fn pdelay_response(clock_id: u64, media: &MediaClock, request: &[u8]) -> Vec<u8> {
    let mut response = vec![0u8; 54];
    let sequence = u16::from_be_bytes([request[30], request[31]]);
    header(&mut response, 0x03, 0x0608, clock_id, sequence, 0, -3);
    timestamp(&mut response, 34, media.nanoseconds());
    response[44..54].copy_from_slice(&request[20..30]);
    response
}

fn pdelay_follow_up(clock_id: u64, media: &MediaClock, request: &[u8]) -> Vec<u8> {
    let mut response = vec![0u8; 54];
    let sequence = u16::from_be_bytes([request[30], request[31]]);
    header(&mut response, 0x0a, 0x0408, clock_id, sequence, 0, -3);
    timestamp(&mut response, 34, media.nanoseconds());
    response[44..54].copy_from_slice(&request[20..30]);
    response
}

/// Grants the rate a receiver asks for with a Signaling message.
fn signaling_grant(clock_id: u64, request: &[u8]) -> Option<Vec<u8>> {
    let mut grants = Vec::new();
    let mut offset = 44; // header plus the target port identity
    while offset + 4 <= request.len() {
        let kind = u16::from_be_bytes([request[offset], request[offset + 1]]);
        let length = u16::from_be_bytes([request[offset + 2], request[offset + 3]]) as usize;
        let end = offset + 4 + length;
        if end > request.len() {
            break;
        }
        if kind == 0x0004 && length >= 6 {
            let duration = u32::from_be_bytes([
                request[offset + 6],
                request[offset + 7],
                request[offset + 8],
                request[offset + 9],
            ])
                .max(300);
            let mut grant = vec![0u8; 12];
            grant[0..2].copy_from_slice(&0x0005u16.to_be_bytes());
            grant[2..4].copy_from_slice(&8u16.to_be_bytes());
            grant[4] = request[offset + 4] & 0xf0;
            grant[5] = request[offset + 5];
            grant[6..10].copy_from_slice(&duration.to_be_bytes());
            grant[11] = 1; // renewal invited
            grants.push(grant);
        }
        offset = end;
    }
    if grants.is_empty() {
        return None;
    }
    let mut response = vec![0u8; 44 + grants.len() * 12];
    let sequence = u16::from_be_bytes([request[30], request[31]]);
    header(
        &mut response,
        0x0c,
        0x0400,
        clock_id,
        sequence,
        0x05,
        0x7f,
    );
    response[34..44].copy_from_slice(&request[20..30]);
    for (index, grant) in grants.iter().enumerate() {
        response[44 + index * 12..56 + index * 12].copy_from_slice(grant);
    }
    Some(response)
}

fn handle_event(
    event: &UdpSocket,
    general: &UdpSocket,
    general_target: SocketAddr,
    clock_id: u64,
    media: &MediaClock,
    request: &[u8],
    from: SocketAddr,
) {
    match request[0] & 0x0f {
        0x01 => {
            tracing::debug!("the receiver asked for a delay measurement: it follows our clock");
            let response = delay_response(clock_id, media, request);
            let _ = general.send_to(&response, SocketAddr::new(general_target.ip(), GENERAL_PORT));
        }
        0x02 => {
            let response = pdelay_response(clock_id, media, request);
            let _ = event.send_to(&response, from);
            let follow_up = pdelay_follow_up(clock_id, media, request);
            let _ = general.send_to(&follow_up, SocketAddr::new(general_target.ip(), GENERAL_PORT));
        }
        _ => {}
    }
}

fn handle_general(general: &UdpSocket, clock_id: u64, request: &[u8], from: SocketAddr) {
    if request[0] & 0x0f != 0x0c {
        return;
    }
    if let Some(response) = signaling_grant(clock_id, request) {
        tracing::debug!("granted the receiver's PTP rate request");
        let _ = general.send_to(&response, from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock() -> u64 {
        clock_id_from_device_id("9E:0A:F1:22:33:44")
    }

    #[test]
    fn the_clock_id_is_the_eui_64_of_the_device_id() {
        // The local bit flips, ff:fe lands in the middle.
        assert_eq!(
            clock_id_from_device_id("9E:0A:F1:22:33:44"),
            u64::from_be_bytes([0x9C, 0x0A, 0xF1, 0xFF, 0xFE, 0x22, 0x33, 0x44])
        );
        assert_eq!(clock_id_from_device_id("not-a-mac"), 0);
    }

    #[test]
    fn a_generated_device_id_is_local_and_unicast() {
        let id = random_device_id();
        let first = u8::from_str_radix(&id[0..2], 16).unwrap();
        assert_eq!(first & 0x02, 0x02, "locally administered");
        assert_eq!(first & 0x01, 0, "unicast");
        assert_eq!(id.split(':').count(), 6);
    }

    #[test]
    fn the_announce_carries_the_clock_id_where_a_slave_reads_it() {
        let packet = announce(clock(), 7);
        assert_eq!(packet.len(), 76);
        // transportSpecific 1, message type 0x0b.
        assert_eq!(packet[0], 0x1b);
        assert_eq!(packet[1], 0x02);
        assert_eq!(u16::from_be_bytes([packet[2], packet[3]]), 76);
        assert_eq!(u16::from_be_bytes([packet[6], packet[7]]), 0x0408);
        assert_eq!(u64::from_be_bytes(packet[20..28].try_into().unwrap()), clock());
        assert_eq!(u16::from_be_bytes([packet[28], packet[29]]), 0x8005);
        assert_eq!(u16::from_be_bytes([packet[30], packet[31]]), 7);
        assert_eq!(packet[47], 128, "priority1");
        assert_eq!(packet[48], 6, "clock class");
        assert_eq!(packet[49], 0x21, "accuracy");
        assert_eq!(packet[52], 128, "priority2");
        assert_eq!(u64::from_be_bytes(packet[53..61].try_into().unwrap()), clock());
        assert_eq!(packet[63], 0x20, "time source");
        assert_eq!(u64::from_be_bytes(packet[68..76].try_into().unwrap()), clock(), "path trace");
    }

    #[test]
    fn a_sync_is_two_step_across_the_two_ports() {
        let media = MediaClock::anchored(1_700_000_000_000);
        let event = UdpSocket::bind("127.0.0.1:0").unwrap();
        let general = UdpSocket::bind("127.0.0.1:0").unwrap();
        let target = event.local_addr().unwrap();
        let mut sequence = 1u16;
        send_sync(
            &event,
            &general,
            target,
            general.local_addr().unwrap(),
            clock(),
            &media,
            &mut sequence,
        );
        let mut sync = [0u8; 64];
        let (len, _) = event.recv_from(&mut sync).unwrap();
        assert_eq!(len, 44);
        assert_eq!(sync[0], 0x10, "Sync on the event port");
        let mut follow_up = [0u8; 128];
        let (len, _) = general.recv_from(&mut follow_up).unwrap();
        assert_eq!(len, 96);
        assert_eq!(follow_up[0], 0x18, "Follow_Up on the general port");
        assert_eq!(&follow_up[30..32], &sync[30..32], "one sequence, two packets");
        assert_eq!(follow_up[80], 0x00);
        assert_eq!(follow_up[81], 0x0d);
        assert_eq!(follow_up[82], 0x93, "Apple's OUI");
        assert_eq!(
            u64::from_be_bytes(follow_up[86..94].try_into().unwrap()),
            clock()
        );
        assert_eq!(sequence, 2);
    }

    #[test]
    fn the_follow_up_timestamp_is_the_media_clock_in_seconds_and_nanoseconds() {
        let anchor_ms = 1_700_123_456_789;
        let media = MediaClock::anchored(anchor_ms);
        let fixed = media.fixed();
        let seconds = fixed >> 32;
        assert_eq!(seconds, anchor_ms / 1000);
        let nanoseconds = media.nanoseconds();
        // The same instant, expressed the way a PTP field wants it: the whole
        // seconds again in the high part, and the millisecond remainder as
        // nanoseconds.
        assert_eq!(nanoseconds / 1_000_000_000, seconds);
        assert!((nanoseconds % 1_000_000_000)
            .abs_diff(anchor_ms % 1000 * 1_000_000)
            < 2_000_000);
    }

    #[test]
    fn a_frame_stamp_follows_the_receiver_clock_and_the_fallback_does_not() {
        let anchored = MediaClock::anchored(5_000);
        let stamp = anchored.frame_stamp(0xdead);
        assert_eq!(
            stamp >> 32,
            5,
            "a frame has to be stamped on the clock the receiver was told"
        );
        assert_eq!(MediaClock::new().frame_stamp(0xdead), 0xdead);
    }

    #[test]
    fn a_delay_request_gets_the_time_this_clock_saw_it() {
        let mut request = [0u8; 44];
        header(&mut request, 0x01, 0x0608, clock(), 21, 0, -3);
        let response = delay_response(clock(), &MediaClock::anchored(9_000), &request);
        assert_eq!(response[0], 0x19);
        assert_eq!(&response[30..32], &request[30..32]);
        // The responder identity is the requester's clock and port.
        assert_eq!(&response[44..52], &request[20..28]);
    }

    #[test]
    fn a_signaling_request_is_granted_for_the_rate_it_asks() {
        let mut request = [0u8; 56];
        header(&mut request, 0x0c, 0x0400, clock(), 5, 0x05, 0x7f);
        // A priority-based rate request: type 0x0004, length 6, Sync (0x10),
        // interval 0xddc9 (1/125 s), duration 4 s.
        request[44..46].copy_from_slice(&0x0004u16.to_be_bytes());
        request[46..48].copy_from_slice(&6u16.to_be_bytes());
        request[48] = 0x10;
        request[50..54].copy_from_slice(&4000u32.to_be_bytes());
        let response = signaling_grant(clock(), &request).expect("a grant");
        assert_eq!(response.len(), 56);
        assert_eq!(u16::from_be_bytes([response[44], response[45]]), 0x0005);
        assert_eq!(u16::from_be_bytes([response[46], response[47]]), 8);
        assert_eq!(response[48] & 0xf0, 0x10, "the message it covers");
        assert_eq!(u32::from_be_bytes([response[50], response[51], response[52], response[53]]), 4000);
        assert_eq!(response[55], 1, "renewal invited");
        // No rate request, nothing to grant.
        assert!(signaling_grant(clock(), &request[..44].to_vec()).is_none());
    }
}
