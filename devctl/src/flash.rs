//! The unattended flash sequence: run `espflash` (optionally after putting the
//! running app into download mode), then wait for the new build to answer.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use device_link::{DeviceDescriptor, RebootTarget};

use crate::device::{Devices, Port};

/// Time the device needs to leave the running app after acknowledging.
const SETTLE: Duration = Duration::from_millis(1500);
/// How often to look for the device again.
const POLL: Duration = Duration::from_millis(500);

/// Runs `espflash` with the given arguments.
pub trait Espflash {
    fn run(&mut self, args: &[OsString]) -> Result<(), String>;
}

#[derive(Debug, Clone)]
pub struct FlashOptions {
    pub elf: PathBuf,
    /// The build id the flashed image must report.
    pub expect_build: String,
    /// Restrict to this port while the device still has it.
    pub port: Option<String>,
    /// `espflash flash --before`.
    pub before: String,
    /// `espflash flash --after`.
    pub after: String,
    pub partition_table: Option<PathBuf>,
    pub bootloader: Option<PathBuf>,
    /// Ask the running app to reboot into download mode first.
    pub reboot: bool,
    /// Run `espflash reset` after flashing.
    pub reset_after: bool,
    /// How long to wait for download mode, and again for the new app.
    pub timeout: Duration,
}

/// Picks the port to talk to: the requested one if present, otherwise the only
/// one there is.
pub fn select_port(ports: &[Port], requested: Option<&str>) -> Result<Port, String> {
    if let Some(port) = ports.iter().find(|p| Some(p.name.as_str()) == requested) {
        return Ok(port.clone());
    }
    match (ports, requested) {
        ([only], None) => Ok(only.clone()),
        (_, Some(name)) => Err(format!("{name} is not an Espressif serial port")),
        ([], None) => Err("no Espressif serial port found".to_string()),
        (many, None) => Err(format!(
            "several devices, pass --port: {}",
            many.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

fn cleared(was: u32) -> String {
    format!("force-download bit is clear (RTC_CNTL_OPTION1_REG was {was:#010x})")
}

/// Flashes `options.elf` and returns what the new build reports.
pub fn flash(
    devices: &mut impl Devices,
    espflash: &mut impl Espflash,
    options: &FlashOptions,
    log: &mut impl FnMut(&str),
) -> Result<DeviceDescriptor, String> {
    let mut port = select_port(&devices.ports()?, options.port.as_deref())?;

    // espflash cannot reset the composite device: only the app can leave it.
    let composite = !port.is_usj();
    let mut rebooted = false;
    if options.reboot || composite {
        (port, rebooted) = enter_download_mode(devices, port, options, log)?;
    }

    // The ROM never clears the force-download bit, so while it is set the
    // reset after flashing lands in download mode again. espflash must still
    // reset the chip itself (`--before usb-reset`): flashing the already
    // listening loader with `no-reset` left the board in download mode even
    // with the bit clear.
    if rebooted {
        let was = devices
            .clear_download_bit(&port.name)?
            .ok_or("the device is in download mode, but its ROM loader does not answer")?;
        log(&cleared(was));
    } else if composite {
        return Err(
            "the composite device did not reboot into download mode; hold the encoder button while tapping RESET, \
             then flash again"
                .to_string(),
        );
    } else if devices.ping(&port.name).is_none() {
        // Possibly stuck in download mode by an earlier `Reboot download`.
        match devices.clear_download_bit(&port.name)? {
            Some(was) => log(&cleared(was)),
            None => log("no app and no ROM loader answering; leaving the reset to espflash"),
        }
    }

    let mut args: Vec<OsString> = ["flash", "--chip", "esp32s3", "--non-interactive", "--port"]
        .map(OsString::from)
        .to_vec();
    args.push(port.name.clone().into());
    args.extend([
        "--before".into(),
        options.before.clone().into(),
        "--after".into(),
        options.after.clone().into(),
    ]);
    if let Some(table) = &options.partition_table {
        args.extend(["--partition-table".into(), table.clone().into()]);
    }
    if let Some(bootloader) = &options.bootloader {
        args.extend(["--bootloader".into(), bootloader.clone().into()]);
    }
    args.push(options.elf.clone().into());
    espflash.run(&args)?;

    if options.reset_after {
        let reset: Vec<OsString> = [
            "reset",
            "--chip",
            "esp32s3",
            "--non-interactive",
            "--port",
            port.name.as_str(),
        ]
        .map(OsString::from)
        .to_vec();
        espflash.run(&reset)?;
    }

    log("flashed; waiting for the app");
    wait_app(devices, &options.expect_build, options.port.as_deref(), options.timeout)
}

/// If the app on `port` answers, reboots it into download mode and returns the
/// port it then appears as, and `true`. A silent port, or firmware too old to
/// acknowledge, stays on `port` and gets `false`.
fn enter_download_mode(
    devices: &mut impl Devices,
    port: Port,
    options: &FlashOptions,
    log: &mut impl FnMut(&str),
) -> Result<(Port, bool), String> {
    let Some(app) = devices.ping(&port.name) else {
        log("no app answering (download mode already?); not rebooting");
        return Ok((port, false));
    };
    log(&format!(
        "app {:?} is running; rebooting into download mode",
        app.build_id
    ));
    if let Err(e) = devices.reboot(&port.name, RebootTarget::Download) {
        log(&format!("{e}; not rebooting"));
        return Ok((port, false));
    }

    let deadline = devices.now() + options.timeout;
    devices.sleep(SETTLE);
    loop {
        // Download mode: a USB-Serial-JTAG port that no app answers on.
        let ports = devices.ports()?;
        let usj: Vec<Port> = ports.into_iter().filter(Port::is_usj).collect();
        let candidate = select_port(&usj, Some(&port.name)).or_else(|_| select_port(&usj, None));
        if let Ok(candidate) = candidate {
            if devices.ping(&candidate.name).is_none() {
                return Ok((candidate, true));
            }
        }
        if devices.now() >= deadline {
            return Err(format!(
                "the device did not enter download mode within {:?}",
                options.timeout
            ));
        }
        devices.sleep(POLL);
    }
}

/// Waits until a device reports build `expected`.
pub fn wait_app(
    devices: &mut impl Devices,
    expected: &str,
    port: Option<&str>,
    timeout: Duration,
) -> Result<DeviceDescriptor, String> {
    let deadline = devices.now() + timeout;
    let mut seen = None;
    loop {
        let ports = devices.ports()?;
        // The port name can change across a reboot, so a requested port that
        // has disappeared does not restrict the search.
        let requested = port.filter(|name| ports.iter().any(|p| p.name == *name));
        for candidate in ports.iter().filter(|p| requested.map_or(true, |name| p.name == name)) {
            if let Some(app) = devices.ping(&candidate.name) {
                if app.build_id == expected {
                    return Ok(app);
                }
                seen = Some(app.build_id);
            }
        }
        if devices.now() >= deadline {
            return Err(match seen {
                Some(other) => format!("expected build {expected:?}, the device runs {other:?}"),
                None => format!("no app answered within {timeout:?}"),
            });
        }
        devices.sleep(POLL);
    }
}

#[cfg(test)]
mod tests;
