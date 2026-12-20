use std::cell::RefCell;
use std::rc::Rc;

use device_link::usb::{COMPOSITE_PID, USJ_PID};

use super::*;

/// What the simulated board is doing.
#[derive(Debug, Clone, PartialEq)]
enum Mode {
    /// The app with this build id runs, on a port with this name and PID.
    App {
        build: String,
        port: &'static str,
        pid: u16,
    },
    Download,
    /// Nothing enumerates.
    Gone,
}

struct Board {
    mode: Mode,
    /// Whether the app acknowledges `Reboot` (old firmware does not).
    acks_reboot: bool,
    /// Whether an acknowledged `Reboot` actually reaches download mode.
    reboot_works: bool,
    reboots: Vec<RebootTarget>,
    espflash_runs: Vec<Vec<String>>,
    /// Mode after `espflash flash` succeeds.
    after_flash: Mode,
    espflash_fails: bool,
    /// Ports whose force-download bit was cleared, in order.
    cleared: Vec<String>,
    clear_fails: bool,
    /// Whether a ROM loader answers on a silent port.
    loader_answers: bool,
    clock: Duration,
}

impl Board {
    fn new(mode: Mode) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            mode,
            acks_reboot: true,
            reboot_works: true,
            reboots: Vec::new(),
            espflash_runs: Vec::new(),
            after_flash: app("new"),
            espflash_fails: false,
            cleared: Vec::new(),
            clear_fails: false,
            loader_answers: true,
            clock: Duration::ZERO,
        }))
    }
}

fn app(build: &str) -> Mode {
    Mode::App {
        build: build.to_string(),
        port: "usj0",
        pid: USJ_PID,
    }
}

struct FakeDevices(Rc<RefCell<Board>>);
struct FakeEspflash(Rc<RefCell<Board>>);

impl Devices for FakeDevices {
    fn ports(&mut self) -> Result<Vec<Port>, String> {
        Ok(match &self.0.borrow().mode {
            Mode::App { port, pid, .. } => vec![Port {
                name: (*port).to_string(),
                pid: *pid,
            }],
            Mode::Download => vec![Port {
                name: "usj0".to_string(),
                pid: USJ_PID,
            }],
            Mode::Gone => Vec::new(),
        })
    }

    fn ping(&mut self, name: &str) -> Option<DeviceDescriptor> {
        match &self.0.borrow().mode {
            Mode::App { build, port, .. } if *port == name => Some(DeviceDescriptor {
                build_id: build.clone(),
                ..Default::default()
            }),
            _ => None,
        }
    }

    fn reboot(&mut self, _port: &str, target: RebootTarget) -> Result<(), String> {
        let mut board = self.0.borrow_mut();
        board.reboots.push(target);
        if !board.acks_reboot {
            return Err("no RebootAck".to_string());
        }
        if board.reboot_works {
            board.mode = Mode::Download;
        }
        Ok(())
    }

    fn clear_download_bit(&mut self, port: &str) -> Result<Option<u32>, String> {
        let mut board = self.0.borrow_mut();
        assert_eq!(board.mode, Mode::Download);
        assert!(board.espflash_runs.is_empty(), "cleared before flashing");
        if board.clear_fails {
            return Err("no reply from the ROM loader".to_string());
        }
        if !board.loader_answers {
            return Ok(None);
        }
        board.cleared.push(port.to_string());
        Ok(Some(1))
    }

    fn now(&mut self) -> Duration {
        self.0.borrow().clock
    }

    fn sleep(&mut self, duration: Duration) {
        self.0.borrow_mut().clock += duration;
    }
}

impl Espflash for FakeEspflash {
    fn run(&mut self, args: &[OsString]) -> Result<(), String> {
        let mut board = self.0.borrow_mut();
        board
            .espflash_runs
            .push(args.iter().map(|a| a.to_string_lossy().into_owned()).collect());
        if board.espflash_fails {
            return Err("espflash exited with 1".to_string());
        }
        if args.first().is_some_and(|a| a == "flash") {
            board.mode = board.after_flash.clone();
        }
        Ok(())
    }
}

fn options() -> FlashOptions {
    FlashOptions {
        elf: "esp32".into(),
        expect_build: "new".to_string(),
        port: None,
        before: "no-reset".to_string(),
        after: "watchdog-reset".to_string(),
        partition_table: Some("partitions.csv".into()),
        bootloader: Some("bootloader.bin".into()),
        reboot: true,
        reset_after: false,
        timeout: Duration::from_secs(10),
    }
}

fn run(board: &Rc<RefCell<Board>>, options: &FlashOptions) -> Result<DeviceDescriptor, String> {
    flash(
        &mut FakeDevices(board.clone()),
        &mut FakeEspflash(board.clone()),
        options,
        &mut |_| {},
    )
}

#[test]
fn a_running_app_is_rebooted_flashed_and_verified() {
    let board = Board::new(app("old"));
    assert_eq!(run(&board, &options()).unwrap().build_id, "new");
    let board = board.borrow();
    assert_eq!(board.reboots, [RebootTarget::Download]);
    assert_eq!(
        board.espflash_runs,
        [[
            "flash",
            "--chip",
            "esp32s3",
            "--non-interactive",
            "--port",
            "usj0",
            "--before",
            "no-reset",
            "--after",
            "watchdog-reset",
            "--partition-table",
            "partitions.csv",
            "--bootloader",
            "bootloader.bin",
            "esp32",
        ]]
    );
}

#[test]
fn a_composite_device_is_flashed_on_the_usj_port_it_turns_into() {
    let board = Board::new(Mode::App {
        build: "old".to_string(),
        port: "cdc0",
        pid: COMPOSITE_PID,
    });
    let options = FlashOptions {
        port: Some("cdc0".to_string()),
        ..options()
    };
    run(&board, &options).unwrap();
    assert_eq!(board.borrow().espflash_runs[0][5], "usj0");
    assert_eq!(board.borrow().cleared, ["usj0"]);
}

fn composite() -> Mode {
    Mode::App {
        build: "old".to_string(),
        port: "cdc0",
        pid: COMPOSITE_PID,
    }
}

#[test]
fn a_composite_device_is_rebooted_even_without_the_reboot_option() {
    let board = Board::new(composite());
    let options = FlashOptions {
        reboot: false,
        before: "usb-reset".to_string(),
        ..options()
    };
    run(&board, &options).unwrap();
    let board = board.borrow();
    assert_eq!(board.reboots, [RebootTarget::Download]);
    assert_eq!(board.cleared, ["usj0"]);
    assert_eq!(board.espflash_runs[0][7], "usb-reset");
}

#[test]
fn a_composite_device_that_does_not_acknowledge_is_not_flashed() {
    let board = Board::new(composite());
    board.borrow_mut().acks_reboot = false;
    assert!(run(&board, &options()).is_err());
    assert!(board.borrow().espflash_runs.is_empty());
}

#[test]
fn a_failure_to_clear_the_download_bit_stops_before_flashing() {
    let board = Board::new(app("old"));
    board.borrow_mut().clear_fails = true;
    assert!(run(&board, &options()).is_err());
    assert!(board.borrow().espflash_runs.is_empty());
}

#[test]
fn a_silent_device_is_flashed_without_a_reboot() {
    let board = Board::new(Mode::Download);
    run(&board, &options()).unwrap();
    assert!(board.borrow().reboots.is_empty());
    assert_eq!(board.borrow().espflash_runs.len(), 1);
}

#[test]
fn firmware_without_reboot_support_is_still_flashed() {
    let board = Board::new(app("old"));
    board.borrow_mut().acks_reboot = false;
    run(&board, &options()).unwrap();
    assert_eq!(board.borrow().espflash_runs.len(), 1);
}

#[test]
fn without_reboot_skips_the_reboot_and_reset_after_runs_espflash_reset() {
    let board = Board::new(app("old"));
    let options = FlashOptions {
        reboot: false,
        reset_after: true,
        ..options()
    };
    run(&board, &options).unwrap();
    let board = board.borrow();
    assert!(board.reboots.is_empty());
    assert_eq!(board.espflash_runs.len(), 2);
    assert_eq!(board.espflash_runs[1][0], "reset");
}

#[test]
fn an_app_that_never_leaves_is_not_flashed() {
    let board = Board::new(app("old"));
    board.borrow_mut().reboot_works = false;
    let error = run(&board, &options()).unwrap_err();
    assert!(error.contains("download mode"), "{error}");
    assert!(board.borrow().espflash_runs.is_empty());
}

#[test]
fn an_espflash_failure_is_reported() {
    let board = Board::new(app("old"));
    board.borrow_mut().espflash_fails = true;
    assert_eq!(run(&board, &options()).unwrap_err(), "espflash exited with 1");
}

#[test]
fn the_old_build_still_running_after_a_flash_is_an_error() {
    let board = Board::new(app("old"));
    board.borrow_mut().after_flash = app("old");
    let error = run(&board, &options()).unwrap_err();
    assert_eq!(error, "expected build \"new\", the device runs \"old\"");
}

#[test]
fn a_board_stuck_in_download_mode_after_flashing_times_out() {
    let board = Board::new(app("old"));
    board.borrow_mut().after_flash = Mode::Download;
    let error = run(&board, &options()).unwrap_err();
    assert!(error.starts_with("no app answered"), "{error}");
    assert!(board.borrow().clock >= Duration::from_secs(10));
}

#[test]
fn no_device_means_nothing_is_run() {
    let board = Board::new(Mode::Gone);
    assert!(run(&board, &options()).is_err());
    assert!(board.borrow().espflash_runs.is_empty());
}

#[test]
fn several_devices_need_an_explicit_port() {
    let ports = [
        Port {
            name: "a".to_string(),
            pid: USJ_PID,
        },
        Port {
            name: "b".to_string(),
            pid: USJ_PID,
        },
    ];
    assert!(select_port(&ports, None).unwrap_err().contains("a, b"));
    assert_eq!(select_port(&ports, Some("b")).unwrap().name, "b");
    assert!(select_port(&ports, Some("c")).is_err());
}

#[test]
fn a_board_left_in_download_mode_has_the_bit_cleared_before_flashing() {
    for reboot in [false, true] {
        let board = Board::new(Mode::Download);
        let options = FlashOptions {
            reboot,
            before: "usb-reset".to_string(),
            ..options()
        };
        run(&board, &options).unwrap();
        let board = board.borrow();
        assert!(board.reboots.is_empty());
        assert_eq!(board.cleared, ["usj0"]);
        assert_eq!(board.espflash_runs.len(), 1);
    }
}

#[test]
fn a_silent_port_without_a_rom_loader_is_still_flashed() {
    let board = Board::new(Mode::Download);
    board.borrow_mut().loader_answers = false;
    run(&board, &options()).unwrap();
    assert!(board.borrow().cleared.is_empty());
    assert_eq!(board.borrow().espflash_runs.len(), 1);
}
