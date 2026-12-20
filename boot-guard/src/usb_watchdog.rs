//! When to give up on the composite USB link. Only the running app can put a
//! composite device into download mode, so a link that cannot carry that
//! request has to fall back to USB-Serial-JTAG on its own.

use std::time::Duration;

/// Time a host that reset the bus has to configure the device.
pub const ENUMERATION_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest the thread serving the serial link may go without a pass.
pub const RX_STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest the USB stack's task may go without answering the serving thread.
/// Longer than [`RX_STALL_TIMEOUT`]: the question is asked by that thread.
pub const TASK_STALL_TIMEOUT: Duration = Duration::from_secs(45);
/// Host deadman: time for the first device-link frame.
pub const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(60);
/// Host deadman: longest silence after that.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// The link as last seen by the thread serving it. The counters only need to
/// change when something happens; they may wrap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkStatus {
    /// USB bus resets since the device started. Zero without a host.
    pub bus_resets: u32,
    /// The host has the device configured.
    pub mounted: bool,
    /// Passes of the serving thread.
    pub rx_beats: u32,
    /// Device-link frames received.
    pub host_frames: u32,
    /// Answers from the USB stack's task.
    pub task_beats: u32,
    /// The host set the CDC port to the safe-mode baud rate
    /// (`device_link::usb::SAFE_MODE_TOUCH_BAUD`).
    pub safe_mode_touched: bool,
}

/// Why the link is given up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    NotEnumerated,
    RxStalled,
    TaskStalled,
    HostSilent,
    /// Not a fault of the link: the host asked for safe mode.
    HostTouch,
}

/// Feed [`UsbWatchdog::check`] about once a second from the moment the
/// composite device starts.
#[derive(Debug, Clone)]
pub struct UsbWatchdog {
    host_deadman: bool,
    enumerated: bool,
    first_reset: Option<Duration>,
    last: LinkStatus,
    beat_at: Duration,
    task_beat_at: Duration,
    frame_at: Duration,
    heard_host: bool,
}

impl UsbWatchdog {
    /// `host_deadman` also gives up when the host stops sending frames. It
    /// is for unattended test runs: it restarts a healthy, idle device.
    #[must_use]
    pub fn new(host_deadman: bool) -> Self {
        Self {
            host_deadman,
            enumerated: false,
            first_reset: None,
            last: LinkStatus::default(),
            beat_at: Duration::ZERO,
            task_beat_at: Duration::ZERO,
            frame_at: Duration::ZERO,
            heard_host: false,
        }
    }

    /// `elapsed` is the time since the composite device started.
    pub fn check(&mut self, elapsed: Duration, status: LinkStatus) -> Option<Fault> {
        if status.rx_beats != self.last.rx_beats {
            self.beat_at = elapsed;
        }
        if status.task_beats != self.last.task_beats {
            self.task_beat_at = elapsed;
        }
        if status.host_frames != self.last.host_frames {
            self.frame_at = elapsed;
            self.heard_host = true;
        }
        self.last = status;
        // Once configured, losing it again is an unplug or a sleeping host.
        self.enumerated |= status.mounted;
        if status.bus_resets > 0 && self.first_reset.is_none() {
            self.first_reset = Some(elapsed);
        }

        if status.safe_mode_touched {
            return Some(Fault::HostTouch);
        }
        if elapsed.saturating_sub(self.beat_at) >= RX_STALL_TIMEOUT {
            return Some(Fault::RxStalled);
        }
        if elapsed.saturating_sub(self.task_beat_at) >= TASK_STALL_TIMEOUT {
            return Some(Fault::TaskStalled);
        }
        if !self.enumerated
            && self
                .first_reset
                .is_some_and(|at| elapsed.saturating_sub(at) >= ENUMERATION_TIMEOUT)
        {
            return Some(Fault::NotEnumerated);
        }
        let allowed = if self.heard_host {
            IDLE_TIMEOUT
        } else {
            FIRST_FRAME_TIMEOUT
        };
        (self.host_deadman && elapsed.saturating_sub(self.frame_at) >= allowed)
            .then_some(Fault::HostSilent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks once a second up to `until`, with the serving thread alive
    /// unless `status` says otherwise, and returns the first fault.
    fn run(
        watchdog: &mut UsbWatchdog,
        from: u64,
        until: u64,
        status: impl Fn(u64) -> LinkStatus,
    ) -> Option<(u64, Fault)> {
        (from..=until).find_map(|s| {
            watchdog
                .check(Duration::from_secs(s), status(s))
                .map(|f| (s, f))
        })
    }

    fn alive(second: u64) -> LinkStatus {
        let beats = u32::try_from(second).expect("small");
        LinkStatus {
            rx_beats: beats,
            task_beats: beats,
            ..LinkStatus::default()
        }
    }

    #[test]
    fn no_host_is_not_a_fault() {
        assert_eq!(run(&mut UsbWatchdog::new(false), 1, 7200, alive), None);
    }

    #[test]
    fn a_host_that_resets_but_never_configures_is_given_up_after_15_s() {
        let status = |s| LinkStatus {
            bus_resets: 3,
            ..alive(s)
        };
        assert_eq!(
            run(&mut UsbWatchdog::new(false), 1, 100, status),
            Some((16, Fault::NotEnumerated))
        );
    }

    #[test]
    fn the_15_s_start_at_the_first_reset_of_a_late_host() {
        let status = |s| LinkStatus {
            bus_resets: u32::from(s >= 300),
            ..alive(s)
        };
        assert_eq!(
            run(&mut UsbWatchdog::new(false), 1, 400, status),
            Some((315, Fault::NotEnumerated))
        );
    }

    #[test]
    fn a_device_that_was_configured_may_be_unplugged() {
        let status = |s| LinkStatus {
            bus_resets: 1,
            mounted: s == 5,
            ..alive(s)
        };
        assert_eq!(run(&mut UsbWatchdog::new(false), 1, 3600, status), None);
    }

    #[test]
    fn a_stalled_serving_thread_is_a_fault_even_when_mounted() {
        let status = |s: u64| LinkStatus {
            bus_resets: 1,
            mounted: true,
            ..alive(s.min(100))
        };
        assert_eq!(
            run(&mut UsbWatchdog::new(false), 1, 1000, status),
            Some((130, Fault::RxStalled))
        );
    }

    #[test]
    fn a_thread_that_never_runs_is_a_fault() {
        assert_eq!(
            run(&mut UsbWatchdog::new(false), 1, 100, |_| {
                LinkStatus::default()
            }),
            Some((30, Fault::RxStalled))
        );
    }

    #[test]
    fn a_stuck_usb_task_is_a_fault_even_when_mounted_and_served() {
        let status = |s: u64| LinkStatus {
            bus_resets: 1,
            mounted: true,
            task_beats: u32::try_from(s.min(100)).expect("small"),
            ..alive(s)
        };
        assert_eq!(
            run(&mut UsbWatchdog::new(false), 1, 1000, status),
            Some((145, Fault::TaskStalled))
        );
    }

    #[test]
    fn a_usb_task_that_never_answers_is_a_fault() {
        let status = |s| LinkStatus {
            task_beats: 0,
            ..alive(s)
        };
        assert_eq!(
            run(&mut UsbWatchdog::new(false), 1, 1000, status),
            Some((45, Fault::TaskStalled))
        );
    }

    #[test]
    fn an_idle_mounted_device_is_left_alone_for_a_day() {
        let status = |s| LinkStatus {
            bus_resets: 1,
            mounted: true,
            ..alive(s)
        };
        assert_eq!(
            run(&mut UsbWatchdog::new(false), 1, 86_400, status),
            None
        );
    }

    #[test]
    fn the_safe_mode_touch_acts_at_once() {
        let status = |s| LinkStatus {
            bus_resets: 1,
            mounted: true,
            safe_mode_touched: s >= 500,
            ..alive(s)
        };
        assert_eq!(
            run(&mut UsbWatchdog::new(false), 1, 1000, status),
            Some((500, Fault::HostTouch))
        );
    }

    #[test]
    fn the_host_deadman_wants_a_first_frame_within_60_s() {
        assert_eq!(
            run(&mut UsbWatchdog::new(true), 1, 1000, alive),
            Some((60, Fault::HostSilent))
        );
    }

    #[test]
    fn the_host_deadman_allows_10_min_of_silence_after_a_frame() {
        let status = |s| LinkStatus {
            host_frames: u32::from(s >= 40),
            ..alive(s)
        };
        assert_eq!(
            run(&mut UsbWatchdog::new(true), 1, 1000, status),
            Some((640, Fault::HostSilent))
        );
    }
}
