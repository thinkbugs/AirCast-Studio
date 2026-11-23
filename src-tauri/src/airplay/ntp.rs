//! The timing port an NTP AirPlay 2 session promises.
//!
//! A control SETUP that says `timingProtocol: NTP` and names a `timingPort` is
//! the same kind of promise PTP is: the receiver sends a 32-byte timing query to
//! that port and schedules pictures using the answer. A sender that names a port
//! it never answers leaves the receiver without an offset — the session
//! negotiates, frames flow, and the screen stays black.
//!
//! This is the responder AirSpan puts on the wire when the operating system
//! refuses the PTP ports: payload type `0xd2` in, `0xd3` out, the query's own
//! reference timestamp echoed back, and the sender's NTP wall clock written twice
//! as the receive and send times.

use anyhow::{Context, Result};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The payload type a receiver uses to ask for the sender's time.
const REQUEST: u8 = 0xd2;
/// The payload type the answer carries.
const RESPONSE: u8 = 0xd3;

/// One live timing port, stopped when the session drops it.
#[derive(Debug)]
pub struct NtpTiming {
    port: u16,
    running: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl NtpTiming {
    /// Bind an ephemeral UDP port on `local` and start answering.
    ///
    /// The caller advertises [`NtpTiming::port`] in the control SETUP and keeps
    /// this alive for the length of the session: the receiver keeps asking, so a
    /// responder that goes away mid-session is a session that goes black.
    pub fn start(local: Ipv4Addr) -> Result<Self> {
        let socket = UdpSocket::bind((IpAddr::V4(local), 0))
            .with_context(|| format!("no UDP port for NTP timing on {local}"))?;
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .context("NTP timing socket read timeout")?;
        let port = socket
            .local_addr()
            .context("NTP timing socket address")?
            .port();
        let running = Arc::new(AtomicBool::new(true));
        let worker_running = Arc::clone(&running);
        let worker = std::thread::Builder::new()
            .name("airplay-ntp".to_string())
            .spawn(move || {
                let mut packet = [0u8; 64];
                while worker_running.load(Ordering::SeqCst) {
                    if let Ok((length, from)) = socket.recv_from(&mut packet) {
                        if let Some(reply) = reply(&packet[..length]) {
                            let _ = socket.send_to(&reply, from);
                        }
                    }
                }
            })
            .context("NTP timing thread")?;
        tracing::info!("NTP timing ready on {local}:{port}");
        Ok(Self {
            port,
            running,
            worker: Some(worker),
        })
    }

    /// The port the control SETUP advertises.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for NtpTiming {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The answer to one query, or `None` when the datagram is not one.
///
/// The reference the receiver put at offset 24 goes back at offset 8 — that is
/// how it matches an answer to its own query — and the current time is written
/// both as the receive and the send stamp, which is the shape a sender with no
/// measurable in-packet latency reports.
fn reply(request: &[u8]) -> Option<[u8; 32]> {
    if request.len() < 32 || request[1] != REQUEST {
        return None;
    }
    let mut response = [0u8; 32];
    response[0] = 0x80;
    response[1] = RESPONSE;
    response[2..4].copy_from_slice(&7u16.to_be_bytes());
    response[8..16].copy_from_slice(&request[24..32]);
    let timestamp = crate::airplay::ptp::compact_ms(crate::airplay::ptp::ntp_epoch_ms())
        .to_be_bytes();
    response[16..24].copy_from_slice(&timestamp);
    response[24..32].copy_from_slice(&timestamp);
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    fn query(reference: [u8; 8]) -> Vec<u8> {
        let mut request = vec![0u8; 32];
        request[0] = 0x80;
        request[1] = REQUEST;
        request[24..32].copy_from_slice(&reference);
        request
    }

    #[test]
    fn a_timing_query_is_answered_with_the_echoed_reference_and_the_senders_clock() {
        let reference = [1, 2, 3, 4, 5, 6, 7, 8];
        let response = reply(&query(reference)).expect("a timing query went unanswered");
        assert_eq!(response[0], 0x80);
        assert_eq!(response[1], RESPONSE);
        assert_eq!(&response[2..4], &7u16.to_be_bytes());
        assert_eq!(&response[8..16], &reference);
        let stamp = u64::from_be_bytes(response[16..24].try_into().unwrap());
        assert_eq!(
            &response[24..32],
            &stamp.to_be_bytes(),
            "the receive and send stamps disagree"
        );
        // Seconds since the NTP epoch: a stamp on the Unix clock is a receiver
        // scheduling 70 years into the past.
        let seconds = stamp >> 32;
        let elapsed = crate::airplay::ptp::ntp_epoch_ms() / 1000 - seconds;
        assert!(elapsed < 5, "{seconds} is {elapsed} seconds behind the NTP clock");
    }

    #[test]
    fn anything_that_is_not_a_timing_query_gets_no_answer() {
        assert!(reply(&query([0; 8])).is_some());
        let mut wrong_type = query([0; 8]);
        wrong_type[1] = 0xd1;
        assert!(reply(&wrong_type).is_none());
        assert!(reply(&query([0; 8])[..31].to_vec()).is_none());
    }

    /// The port the SETUP names has to answer a real datagram, or the session
    /// this object belongs to is the black screen the module exists to prevent.
    #[test]
    fn the_responder_answers_a_query_from_across_a_real_socket() {
        let timing = NtpTiming::start(Ipv4Addr::LOCALHOST).expect("an ephemeral UDP port");
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server: SocketAddr =
            format!("127.0.0.1:{}", timing.port()).parse().unwrap();
        client.send_to(&query([9; 8]), server).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut response = [0u8; 64];
        let (length, _) = client.recv_from(&mut response).unwrap();
        assert_eq!(length, 32);
        assert_eq!(response[1], RESPONSE);
        assert_eq!(&response[8..16], &[9; 8]);
    }
}
