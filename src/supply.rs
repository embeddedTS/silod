use std::fs;
use std::io;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::uevent::UeventListener;

#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Event {
    NoChange,
    PowerFail,
    PowerRestored,
    FullyCharged,
    InitialCharge,
    Critical,
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Event::NoChange => "NoChange",
            Event::PowerFail => "PowerFail",
            Event::PowerRestored => "PowerRestored",
            Event::FullyCharged => "FullyCharged",
            Event::InitialCharge => "InitialCharge",
            Event::Critical => "Critical",
        };
        write!(f, "{s}")
    }
}

pub struct Supply {
    driver_name: String,
    base_path: PathBuf,
    uevent: UeventListener,
    current_event: Event,
    critical_pct: Option<u32>,
    initial_sample: bool,
}

impl Supply {
    pub fn new(critical_pct: Option<u32>) -> io::Result<Self> {
        if critical_pct.is_some_and(|pct| pct > 100) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "critical_pct must be at most 100"));
        }
        let driver_name = "silo".to_string();
        let base_path = PathBuf::from("/sys/class/power_supply").join(&driver_name);

        Self::verify_power_supply(&base_path)?;

        let uevent = UeventListener::connect()?;
        Ok(Supply {
            driver_name,
            base_path,
            uevent,
            current_event: Event::InitialCharge,
            critical_pct,
            initial_sample: true,
        })
    }

    pub fn wait_event(&mut self) -> io::Result<Event> {
        if !self.initial_sample {
            self.uevent.wait_event(&self.driver_name)?;
        }
        self.initial_sample = false;
        // Queued notifications may predate startup or a slow hook.
        let snapshot = fs::read_to_string(self.base_path.join("uevent"))?;
        let ret = next_event(&snapshot, self.critical_pct, &mut self.current_event)?;
        if ret != Event::NoChange {
            log::info!(
                "New event: {}",
                self.current_event
            );
        }
        Ok(ret)
    }

    pub fn apply_config(&self, cfg: &Config) -> io::Result<()> {
        if let Some(enable_charging) = cfg.enable_charging {
            let key = "charge_behaviour";
            let value = if enable_charging { "auto" }
                        else { "inhibit-charge" };
            
            fs::write(self.base_path.join(key), format!("{value}\n"))?;
            let selected = format!("[{value}]");
            match self.sysfs_read_str(key) {
                Ok(actual) if actual == value || actual.split_whitespace().any(|v| v == selected) => {}
                Ok(actual) => log::warn!("requested {key}={value}, but driver reports {actual}"),
                Err(e) if e.raw_os_error() == Some(libc::ENODATA) => {}
                Err(e) => return Err(e),
            }
        }

        if let Some(min_power_on_pct) = cfg.min_power_on_pct {
            let key = "device/min_power_on_pct";
            let value = min_power_on_pct;
            
            let res = self.sysfs_write_u32(key, value);
            self.log_attr_result(key, value, res);
        }

        if let Some(startup_charge_current_ma) = cfg.startup_charge_current_ma {
            let key = "startup_charge_current_ma";
            let value = startup_charge_current_ma;
            
            let res = self.sysfs_write_u32(key, value);
            self.log_attr_result(key, value, res);
        } else if let Some(startup_charge_current_pct) = cfg.startup_charge_current_pct
            && self.base_path.join("startup_charge_current_ma").try_exists()?
        {
            let max_ma = self.sysfs_read_u32("constant_charge_current_max")?;
            let key = "startup_charge_current_ma";
            let value = (startup_charge_current_pct.saturating_mul(max_ma) / 100).clamp(0, max_ma);
            let res = self.sysfs_write_u32(key, value);
            self.log_attr_result(key, value, res);
        }

        if let Some(value) = cfg.critical_pct {
            let key = "capacity_alert_min";
            if self.base_path.join(key).try_exists()? {
                let actual = self.sysfs_write_u32(key, value)?;
                if actual != value {
                    return Err(io::Error::other(format!(
                        "requested {key}={value}, but driver reports {actual}"
                    )));
                }
            }
        }

        Ok(())
    }

    fn verify_power_supply(dir: &Path) -> io::Result<()> {
        if dir.is_dir() {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
    }

    fn log_attr_result(&self, key: &str, requested: u32, res: io::Result<u32>) {
        match res {
            Ok(actual) if actual == requested => {
                log::info!("{key} set to {actual}");
            }
            Ok(actual) => {
                log::warn!("requested {key}={requested}, but driver reports {actual}");
            }
            Err(e) => {
                log::warn!("failed to set/read {key}: {e}");
            }
        }
    }

    fn sysfs_read_u32(&self, attr: &str) -> io::Result<u32> {
        let path = self.base_path.join(attr);
        let value = fs::read_to_string(&path)?;
        let value = value.trim().parse::<u32>().map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("Failed to parse '{value}': {e}")))?;

        Ok(value)
    }

    fn sysfs_read_str(&self, attr: &str) -> io::Result<String> {
        let path = self.base_path.join(attr);
        let content = fs::read_to_string(&path)?;
        Ok(content.trim().to_string())
    }

    fn sysfs_write_u32(&self, attr: &str, requested: u32) -> io::Result<u32> {
        let path = self.base_path.join(attr);
        fs::write(&path, format!("{requested}\n"))?;
        self.sysfs_read_u32(attr)
    }

}

fn next_event(snapshot: &str, threshold: Option<u32>, previous: &mut Event) -> io::Result<Event> {
    if snapshot.lines().any(|line| line == "POWER_SUPPLY_CHARGE_BEHAVIOUR=inhibit-charge") {
        *previous = Event::InitialCharge;
        return Ok(Event::NoChange);
    }

    let event = evaluate_event(snapshot, threshold, *previous)?;
    if event != Event::NoChange {
        *previous = event;
    }
    Ok(event)
}

fn evaluate_event(snapshot: &str, configured: Option<u32>, previous: Event) -> io::Result<Event> {
    let property = |key: &str| {
        snapshot.lines().find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name == key).then_some(value)
        }).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("missing {key}")))
    };
    let number = |key: &str| {
        property(key)?.parse::<u32>().map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("invalid {key}: {e}"))
        })
    };

    let threshold = match configured {
        Some(pct) => pct,
        None => number("POWER_SUPPLY_CAPACITY_ALERT_MIN").map_err(|e| {
            io::Error::new(e.kind(), format!("{e}; set critical_pct in /etc/silod/silo.toml"))
        })?,
    };
    if threshold > 100 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid critical percentage"));
    }
    let capacity = number("POWER_SUPPLY_CAPACITY")?;
    let online = number("POWER_SUPPLY_ONLINE")? == 1;
    let status = property("POWER_SUPPLY_STATUS")?;

    Ok(if !online && capacity < threshold {
        Event::Critical
    } else if !online && previous != Event::PowerFail {
        Event::PowerFail
    } else if online && matches!(previous, Event::PowerFail | Event::Critical) {
        Event::PowerRestored
    } else if online && previous != Event::FullyCharged && (status == "Full" || capacity == 100) {
        Event::FullyCharged
    } else {
        Event::NoChange
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFLINE: &str = "POWER_SUPPLY_ONLINE=0\nPOWER_SUPPLY_STATUS=Unknown\nPOWER_SUPPLY_CAPACITY=50\n";
    const ONLINE: &str = "POWER_SUPPLY_ONLINE=1\nPOWER_SUPPLY_STATUS=Unknown\nPOWER_SUPPLY_CAPACITY=5\n";

    #[test]
    fn disabling_suppresses_events_until_reenabled() {
        let mut previous = Event::PowerFail;
        for sample in [OFFLINE, ONLINE] {
            let disabled = format!("{sample}POWER_SUPPLY_CHARGE_BEHAVIOUR=inhibit-charge\n");
            assert_eq!(next_event(&disabled, Some(60), &mut previous).unwrap(), Event::NoChange);
        }
        assert_eq!(next_event(ONLINE, Some(60), &mut previous).unwrap(), Event::NoChange);
        assert_eq!(next_event(OFFLINE, Some(60), &mut previous).unwrap(), Event::Critical);
    }

    #[test]
    fn configured_threshold_takes_precedence() {
        let sample = format!("{OFFLINE}POWER_SUPPLY_CAPACITY_ALERT_MIN=25\n");
        assert_eq!(evaluate_event(&sample, Some(60), Event::InitialCharge).unwrap(), Event::Critical);
        assert_eq!(evaluate_event(&sample, None, Event::InitialCharge).unwrap(), Event::PowerFail);
    }

    #[test]
    fn missing_threshold_requires_configuration() {
        assert!(evaluate_event(OFFLINE, None, Event::InitialCharge).is_err());
        assert_eq!(evaluate_event(OFFLINE, Some(60), Event::InitialCharge).unwrap(), Event::Critical);
    }

    #[test]
    fn depleted_supply_can_charge_on_external_power() {
        assert_eq!(evaluate_event(ONLINE, Some(60), Event::InitialCharge).unwrap(), Event::NoChange);
        assert_eq!(evaluate_event(ONLINE, Some(60), Event::PowerFail).unwrap(), Event::PowerRestored);
    }
}
