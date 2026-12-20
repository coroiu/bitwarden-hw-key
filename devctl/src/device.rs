//! Talking to devices: what `flash` and `wait-app` need from the outside
//! world (the [`Devices`] trait) and its serial-port implementation.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use device_link::usb::{COMPOSITE_PID, ESPRESSIF_VID, SAFE_MODE_TOUCH_BAUD, USJ_PID};
use device_link::{
    encode_frame, from_cbor, to_cbor, Decoder, DeviceDescriptor, FidoTestDecision, Frame, MessageType, RebootTarget,
    FIDO_TEST_APPLIED, FIDO_TEST_LOG_PREFIX,
};
use serialport::{SerialPort, SerialPortType};

use crate::rom;

/// How long a FIDO decision waits: approving signs before the device answers.
const DECISION_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a `Ping` or `Reboot` waits for its reply.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// USB serial ignores the rate; the API requires one.
const BAUD: u32 = 115_200;
const _: () = assert!(BAUD != SAFE_MODE_TOUCH_BAUD);

/// A serial port belonging to an Espressif USB device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub name: String,
    pub pid: u16,
}

impl Port {
    /// The chip's own USB-Serial-JTAG, which both the app and the ROM
    /// download mode appear as.
    pub fn is_usj(&self) -> bool {
        self.pid == USJ_PID
    }
}

/// Everything `devctl` does with a device, plus the passing of time, so the
/// flash sequence can run against fakes.
pub trait Devices {
    /// The Espressif serial ports present right now.
    fn ports(&mut self) -> Result<Vec<Port>, String>;
    /// `Ping`s `port`; `None` if nothing answers.
    fn ping(&mut self, port: &str) -> Option<DeviceDescriptor>;
    /// Sends `Reboot` and waits for the `RebootAck`.
    fn reboot(&mut self, port: &str, target: RebootTarget) -> Result<(), String>;
    /// Clears the force-download bit of a chip in download mode and returns
    /// the register's previous value; `None` if no ROM loader answers.
    fn clear_download_bit(&mut self, port: &str) -> Result<Option<u32>, String>;
    /// Time since an arbitrary fixed point.
    fn now(&mut self) -> Duration;
    fn sleep(&mut self, duration: Duration);
}

/// Whether a port with these USB ids and name is one of ours. macOS lists
/// every port twice; only the `cu.` (call-out) node is used.
fn is_device_port(name: &str, vid: u16, pid: u16) -> bool {
    vid == ESPRESSIF_VID && (pid == USJ_PID || pid == COMPOSITE_PID) && !name.starts_with("/dev/tty.")
}

/// [`Devices`] over the host's real serial ports. Never touches DTR/RTS,
/// which would reset the chip.
pub struct SerialDevices {
    started: Instant,
}

impl SerialDevices {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

/// Opens `port` with a short read timeout, so callers can poll a deadline.
pub fn open(port: &str) -> Result<Box<dyn SerialPort>, String> {
    serialport::new(port, BAUD)
        .timeout(Duration::from_millis(100))
        .open()
        .map_err(|e| format!("cannot open {port}: {e}"))
}

/// Writes one frame, then reads until a frame of type `reply` arrives.
fn exchange(port: &str, request: MessageType, payload: &[u8], reply: MessageType) -> Result<Frame, String> {
    exchange_until(port, request, payload, REPLY_TIMEOUT, |frame| (frame.msg_type == reply).then_some(frame))
        .and_then(|found| found.ok_or_else(|| format!("no {reply:?} from {port} within {REPLY_TIMEOUT:?}")))
}

/// Sends a FIDO test decision and reads the device's log for its outcome.
pub fn fido_decision(port: &str, decision: &FidoTestDecision) -> Result<(), String> {
    let payload = to_cbor(decision).map_err(|e| e.to_string())?;
    let outcome = exchange_until(port, MessageType::FidoTestDecision, &payload, DECISION_TIMEOUT, |frame| {
        (frame.msg_type == MessageType::Log)
            .then(|| decision_outcome(&String::from_utf8_lossy(&frame.payload)))
            .flatten()
    })?;
    outcome.unwrap_or_else(|| Err(format!("{port} did not report an outcome within {DECISION_TIMEOUT:?}")))
}

/// `None` for a log line that is not about a decision.
fn decision_outcome(line: &str) -> Option<Result<(), String>> {
    let (_, outcome) = line.split_once(FIDO_TEST_LOG_PREFIX)?;
    Some(if outcome == FIDO_TEST_APPLIED {
        Ok(())
    } else {
        Err(outcome.to_string())
    })
}

/// Writes one frame, then reads until `found` accepts a frame; `None` if none
/// did within `timeout`.
fn exchange_until<T>(
    port: &str,
    request: MessageType,
    payload: &[u8],
    timeout: Duration,
    mut found: impl FnMut(Frame) -> Option<T>,
) -> Result<Option<T>, String> {
    let mut serial = open(port)?;
    let bytes = encode_frame(request, 0, payload).map_err(|e| format!("cannot frame {request:?}: {e:?}"))?;
    serial
        .write_all(&bytes)
        .map_err(|e| format!("cannot write to {port}: {e}"))?;

    let deadline = Instant::now() + timeout;
    let mut decoder = Decoder::new();
    let mut buf = [0u8; 1024];
    while Instant::now() < deadline {
        match serial.read(&mut buf) {
            Ok(n) => decoder.feed(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(format!("cannot read from {port}: {e}")),
        }
        while let Some(result) = decoder.poll() {
            // Other frames, boot text and other noise are skipped.
            if let Some(value) = result.ok().and_then(&mut found) {
                return Ok(Some(value));
            }
        }
    }
    Ok(None)
}

impl Devices for SerialDevices {
    fn ports(&mut self) -> Result<Vec<Port>, String> {
        let all = serialport::available_ports().map_err(|e| format!("cannot list serial ports: {e}"))?;
        Ok(all
            .into_iter()
            .filter_map(|info| match info.port_type {
                SerialPortType::UsbPort(usb) if is_device_port(&info.port_name, usb.vid, usb.pid) => Some(Port {
                    name: info.port_name,
                    pid: usb.pid,
                }),
                _ => None,
            })
            .collect())
    }

    fn ping(&mut self, port: &str) -> Option<DeviceDescriptor> {
        let frame = exchange(port, MessageType::Ping, &[], MessageType::Pong).ok()?;
        from_cbor(&frame.payload).ok()
    }

    fn reboot(&mut self, port: &str, target: RebootTarget) -> Result<(), String> {
        let payload = to_cbor(&target).map_err(|e| e.to_string())?;
        exchange(port, MessageType::Reboot, &payload, MessageType::RebootAck).map(drop)
    }

    fn clear_download_bit(&mut self, port: &str) -> Result<Option<u32>, String> {
        let mut serial = open(port)?;
        rom::clear_download_bit(&mut serial)
    }

    fn now(&mut self) -> Duration {
        self.started.elapsed()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_outcomes_are_read_from_log_lines() {
        assert_eq!(decision_outcome("INFO a::b: fido-test: applied"), Some(Ok(())));
        assert_eq!(
            decision_outcome("WARN a::b: fido-test: refused: no such prompt is pending"),
            Some(Err("refused: no such prompt is pending".to_string()))
        );
        assert_eq!(
            decision_outcome("INFO a::b: fido-test: ignored in this build"),
            Some(Err("ignored in this build".to_string()))
        );
        assert_eq!(decision_outcome("INFO a::b: something else"), None);
    }

    #[test]
    fn only_espressif_call_out_ports_are_device_ports() {
        assert!(is_device_port("/dev/cu.usbmodem1101", ESPRESSIF_VID, USJ_PID));
        assert!(is_device_port("/dev/cu.usbmodem1103", ESPRESSIF_VID, COMPOSITE_PID));
        assert!(!is_device_port("/dev/tty.usbmodem1101", ESPRESSIF_VID, USJ_PID));
        assert!(!is_device_port("/dev/cu.usbserial", 0x10C4, 0xEA60));
        assert!(!is_device_port("/dev/cu.usbmodem1", ESPRESSIF_VID, 0x0002));
    }
}
