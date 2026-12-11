mod config;
mod supply;
mod scripts;
mod uevent;

use std::io::{self, IsTerminal};
use log::LevelFilter;
use simple_logger::SimpleLogger;
use syslog::Facility;
use std::process::{exit, Command};

use supply::{Supply, Event};

const CONFIG_PATH: &str = "/etc/silod/silo.toml";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut dry_run = false;
    for arg in std::env::args_os().skip(1) {
        if arg == "--help" || arg == "-h" {
            println!("Usage: silod [OPTIONS]\n");
            println!("Options:");
            println!("  -h, --help     Print usage");
            println!("  -n, --dry-run  Log power events without running scripts or shutting down");
            println!("  -V, --version  Print version");
            return Ok(());
        }
        if arg == "--version" || arg == "-V" {
            let version = env!("CARGO_PKG_VERSION");
            println!("silod {version}");
            return Ok(());
        }
        if arg == "--dry-run" || arg == "-n" {
            dry_run = true;
        }
    }

    /* If run in a tty, print to the terminal. Otherwise, log to syslog. */
    if io::stdout().is_terminal() {
        SimpleLogger::new()
            .with_level(LevelFilter::Info)
            .init()?;
    } else {
        syslog::init_unix(Facility::LOG_DAEMON, LevelFilter::Info)?;
    }

    let cfg = match config::Config::load(CONFIG_PATH) {
        Ok(c)  => c,
        Err(e) => {
            log::error!("failed to load {CONFIG_PATH}: {e}");
            exit(1);
        }
    };

    let mut supply = match Supply::new(cfg.critical_pct) {
        Ok(s) => s,
        Err(e) => {
            if e.kind() == io::ErrorKind::NotFound {
                log::info!("no silo hardware found — exiting");
                exit(0);
            } else {
                log::error!("failed to initialize supply: {e}");
                exit(1);
            }
        }
    };
    let driver = std::fs::read_link("/sys/class/power_supply/silo/device/driver")?;
    let (action, flag) = if driver.file_name() == Some(std::ffi::OsStr::new("ts-supervisor-silo")) {
        ("reboot", "-r")
    } else {
        ("poweroff", "-P")
    };
    supply.apply_config(&cfg)?;

    loop {
        match supply.wait_event()? {
            supply::Event::NoChange => continue,

            e @ Event::Critical => {
                if dry_run {
                    log::warn!("(dry-run) would {action} with shutdown {flag} now");
                    continue;
                }

                scripts::run(e)?;
                log::warn!("critical event processed — requesting {action}: shutdown {flag} now");
                match Command::new("shutdown").args([flag, "now"]).status() {
                    Ok(status) if status.success() => return Ok(()),
                    Ok(status) => log::error!("failed to {action}: shutdown exited with {status}"),
                    Err(err) => log::error!("failed to {action}: could not run shutdown: {err}"),
                }
                exit(1);
            }

            e =>  {
                if dry_run {
                    log::info!("(dry-run) would run script for event: {e:?}");
                    continue;
                }

                scripts::run(e)?
            }
        }
    }
}
