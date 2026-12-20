//! `devctl`: inspect, reboot and flash the hardware key over USB serial.

mod device;
mod flash;
mod rom;

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use device_link::{Decoder, DeviceDescriptor, FidoTestDecision, MessageType, RebootTarget};

use crate::device::{Devices, SerialDevices};
use crate::flash::{select_port, Espflash, FlashOptions};

#[derive(Parser)]
#[command(about = "Inspect, reboot and flash the hardware key over USB serial")]
struct Cli {
    /// Serial port; needed only when several devices are attached.
    #[arg(long, global = true)]
    port: Option<String>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List Espressif serial ports and what answers on each.
    Ports,
    /// Print the device descriptor.
    Ping,
    /// Print the device's log messages until interrupted.
    Monitor,
    /// Restart the device. `download` sets a bit that espflash never clears:
    /// `flash` clears it, or see `clear-download-bit`.
    Reboot { target: Target },
    /// Wait for the app with the given build id to answer.
    WaitApp {
        #[arg(long)]
        expect_build: String,
        /// Seconds.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
    },
    /// Clear the force-download bit of a chip that is in download mode. The
    /// chip stays in download mode: restart it with `espflash board-info
    /// --before usb-reset --after watchdog-reset`, or use `flash` instead.
    ClearDownloadBit,
    /// Answer the pending FIDO prompt (`fido-test-approve` firmware only).
    #[command(subcommand)]
    FidoDecision(Decision),
    /// Flash an ELF and check that it comes up. Run from the workspace root.
    Flash(FlashArgs),
}

#[derive(Args)]
struct FlashArgs {
    elf: PathBuf,
    /// `espflash flash --before`. After a Download reboot the chip only
    /// boots the new app if espflash resets it itself (usb-reset).
    #[arg(long, default_value = "usb-reset")]
    before: String,
    /// `espflash flash --after`.
    #[arg(long, default_value = "watchdog-reset")]
    after: String,
    /// Build id to wait for [default: the one embedded in the ELF].
    #[arg(long)]
    expect_build: Option<String>,
    /// [default: ./partitions.csv]
    #[arg(long)]
    partition_table: Option<PathBuf>,
    /// [default: bootloader.bin next to the ELF, if there is one]
    #[arg(long)]
    bootloader: Option<PathBuf>,
    /// Ask the app to reboot into download mode first. Implied for a composite
    /// device.
    #[arg(long)]
    reboot: bool,
    /// Run `espflash reset` after flashing.
    #[arg(long)]
    reset_after: bool,
    /// Seconds to wait for download mode, and again for the app.
    #[arg(long, default_value_t = 30)]
    timeout: u64,
}

#[derive(Subcommand)]
enum Decision {
    Approve {
        /// Entry to choose in the account picker, from 0.
        #[arg(long)]
        account: Option<u8>,
        /// Device PIN digits.
        #[arg(long)]
        pin: Option<String>,
    },
    Deny,
    /// Start NFC mode, as the device's PIN screen does (no prompt involved).
    NfcMode {
        /// Device PIN digits.
        #[arg(long)]
        pin: String,
    },
    /// End NFC mode.
    EndNfcMode,
}

impl From<Decision> for FidoTestDecision {
    fn from(decision: Decision) -> Self {
        match decision {
            Decision::Approve { account, pin } => Self::Approve {
                account_index: account,
                pin,
            },
            Decision::Deny => Self::Deny,
            Decision::NfcMode { pin } => Self::NfcMode { pin },
            Decision::EndNfcMode => Self::EndNfcMode,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Target {
    Normal,
    Safe,
    Download,
}

impl From<Target> for RebootTarget {
    fn from(target: Target) -> Self {
        match target {
            Target::Normal => Self::Normal,
            Target::Safe => Self::SafeUsb,
            Target::Download => Self::Download,
        }
    }
}

struct EspflashCommand;

impl Espflash for EspflashCommand {
    fn run(&mut self, args: &[OsString]) -> Result<(), String> {
        let line: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
        eprintln!("$ espflash {}", line.join(" "));
        let status = Command::new("espflash")
            .args(args)
            .status()
            .map_err(|e| format!("cannot run espflash: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("espflash failed: {status}"))
        }
    }
}

fn print_descriptor(app: &DeviceDescriptor) {
    println!("name:       {}", app.name);
    println!("fw_version: {}", app.fw_version);
    println!("panel:      {}x{}", app.panel_w, app.panel_h);
    println!("build_id:   {}", app.build_id);
    println!("features:   {}", app.features.join(","));
    println!("usb_mode:   {}", app.usb_mode);
    if let Some(boot) = &app.boot {
        println!(
            "boot:       reset_reason={} crash_count={}",
            boot.reset_reason, boot.crash_count
        );
        if let Some(panic) = &boot.last_panic {
            println!("last_panic: {panic:?}");
        }
    }
}

fn monitor(port: &str) -> Result<(), String> {
    let mut serial = device::open(port)?;
    let mut decoder = Decoder::new();
    let mut buf = [0u8; 1024];
    loop {
        match serial.read(&mut buf) {
            Ok(0) => return Err(format!("{port} closed")),
            Ok(n) => decoder.feed(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(format!("cannot read from {port}: {e}")),
        }
        while let Some(result) = decoder.poll() {
            if let Ok(frame) = result {
                if frame.msg_type == MessageType::Log {
                    println!("{}", String::from_utf8_lossy(&frame.payload));
                }
            }
        }
    }
}

fn flash_options(args: FlashArgs, port: Option<String>) -> Result<FlashOptions, String> {
    let image = std::fs::read(&args.elf).map_err(|e| format!("cannot read {}: {e}", args.elf.display()))?;
    let expect_build = args
        .expect_build
        .or_else(|| device_link::build_id::extract(&image))
        .ok_or("the ELF carries no build id; pass --expect-build")?;

    // Without the project's table espflash writes its default one, which has
    // no vault partition, and the app panics at boot.
    let partition_table = args.partition_table.unwrap_or_else(|| PathBuf::from("partitions.csv"));
    if !partition_table.is_file() {
        return Err(format!(
            "no partition table at {}; pass --partition-table",
            partition_table.display()
        ));
    }
    let bootloader = args.bootloader.or_else(|| {
        let sibling = args
            .elf
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("bootloader.bin");
        sibling.is_file().then_some(sibling)
    });

    Ok(FlashOptions {
        elf: args.elf,
        expect_build,
        port,
        before: args.before,
        after: args.after,
        partition_table: Some(partition_table),
        bootloader,
        reboot: args.reboot,
        reset_after: args.reset_after,
        timeout: Duration::from_secs(args.timeout),
    })
}

fn run(cli: Cli) -> Result<(), String> {
    let mut devices = SerialDevices::new();
    let port = cli.port;
    let selected = |devices: &mut SerialDevices| select_port(&devices.ports()?, port.as_deref());

    match cli.command {
        Cmd::Ports => {
            for found in devices.ports()? {
                let mode = match devices.ping(&found.name) {
                    Some(app) if app.usb_mode.is_empty() => "app (does not report a mode)".to_string(),
                    Some(app) => app.usb_mode,
                    None => "no reply (download mode, or no app)".to_string(),
                };
                println!("{}  303a:{:04x}  {mode}", found.name, found.pid);
            }
        }
        Cmd::Ping => {
            let found = selected(&mut devices)?;
            let app = devices
                .ping(&found.name)
                .ok_or_else(|| format!("no reply from {}", found.name))?;
            print_descriptor(&app);
        }
        Cmd::Monitor => monitor(&selected(&mut devices)?.name)?,
        Cmd::Reboot { target } => {
            let found = selected(&mut devices)?;
            devices.reboot(&found.name, target.into())?;
            println!("rebooting");
        }
        Cmd::WaitApp { expect_build, timeout } => {
            let app = flash::wait_app(
                &mut devices,
                &expect_build,
                port.as_deref(),
                Duration::from_secs(timeout),
            )?;
            print_descriptor(&app);
        }
        Cmd::ClearDownloadBit => {
            let found = selected(&mut devices)?;
            let was = devices
                .clear_download_bit(&found.name)?
                .ok_or_else(|| format!("no ROM loader answers on {}: is the chip in download mode?", found.name))?;
            println!("RTC_CNTL_OPTION1_REG was {was:#010x}, force-download bit now clear");
        }
        Cmd::FidoDecision(decision) => {
            let found = selected(&mut devices)?;
            device::fido_decision(&found.name, &decision.into())?;
            println!("applied");
        }
        Cmd::Flash(args) => {
            let options = flash_options(args, port)?;
            eprintln!("expecting build {}", options.expect_build);
            let app = flash::flash(&mut devices, &mut EspflashCommand, &options, &mut |line| {
                eprintln!("{line}");
            })?;
            print_descriptor(&app);
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
