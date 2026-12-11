use std::{fs, io};

pub enum CriticalAction {
    Reboot,
    PowerOff,
}

impl CriticalAction {
    pub fn detect() -> io::Result<Self> {
        const DRIVER_LINK: &str = "/sys/class/power_supply/silo/device/driver";
        let driver = fs::read_link(DRIVER_LINK).map_err(|err| {
            io::Error::new(err.kind(), format!("cannot read {DRIVER_LINK}: {err}"))
        })?;
        let name = driver.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("no driver name in {DRIVER_LINK} target"),
            )
        })?;

        Ok(match name.to_str() {
            Some("ts-supervisor-silo") => Self::Reboot,
            _ => Self::PowerOff,
        })
    }

    pub fn shutdown_args(&self) -> (&'static str, &'static str) {
        match self {
            Self::Reboot => ("reboot", "-r"),
            Self::PowerOff => ("poweroff", "-P"),
        }
    }
}
