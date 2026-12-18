use std::{fs, io, path::Path};

pub fn shutdown_action(base: &Path) -> io::Result<(&'static str, &'static str)> {
    let driver = fs::read_link(base.join("device/driver"))?;
    match driver.file_name().and_then(|name| name.to_str()) {
        Some("ts-supervisor-silo") => Ok(("reboot", "-r")),
        Some(_) => Ok(("poweroff", "-P")),
        None => Err(io::Error::other("invalid SILO driver name")),
    }
}
