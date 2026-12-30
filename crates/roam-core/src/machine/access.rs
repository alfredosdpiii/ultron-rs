use crate::access::Audience;
use crate::id::MachineId;
use crate::ports::machine::{MachineAccess, MachineDenial, MachinePlatform, MachineStatus};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fmt;

pub const THIS_DEVICE_KIND: &str = "pi.this-device";
pub const THIS_DEVICE_LABEL: &str = "This device";

/// Computes effective machine access from a party's audience and granted ticks.
///
/// Mirrors upstream `accessOfTicks`:
/// - `Audience::Agents`: `Use` iff `"work"` tick is granted, else `None`.
/// - `Audience::People`: `Use` with `"use"`, `Read` with `"read"`, else `None`.
pub fn access_of_ticks(audience: Audience, ticks: Option<&[&str]>) -> MachineAccess {
    let Some(ticks) = ticks else {
        return MachineAccess::None;
    };
    match audience {
        Audience::Agents => {
            if ticks.contains(&"work") {
                MachineAccess::Use
            } else {
                MachineAccess::None
            }
        }
        Audience::People => {
            if ticks.contains(&"use") {
                MachineAccess::Use
            } else if ticks.contains(&"read") {
                MachineAccess::Read
            } else {
                MachineAccess::None
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MachineAccessError {
    AccessDenied {
        required: MachineAccess,
        actual: MachineAccess,
        denial: MachineDenial,
    },
}

impl fmt::Display for MachineAccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied {
                required,
                actual,
                denial,
            } => write!(
                f,
                "machine access denied (required={required:?}, actual={actual:?}): {}",
                denial.text
            ),
        }
    }
}

impl std::error::Error for MachineAccessError {}

/// Authorization boundary for machine operations.
///
/// Refuses callers lacking `Work`/`Use` before any process, PTY, or HTTP proxy is launched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MachineRule;

impl MachineRule {
    pub fn authorize_read(audience: Audience, ticks: Option<&[&str]>) -> Result<MachineAccess, MachineAccessError> {
        let actual = access_of_ticks(audience, ticks);
        match actual {
            MachineAccess::Read | MachineAccess::Use => Ok(actual),
            MachineAccess::None => Err(MachineAccessError::AccessDenied {
                required: MachineAccess::Read,
                actual,
                denial: MachineDenial {
                    text: "caller lacks read or work access to this machine".to_owned(),
                    message_key: "machine.access.read_denied".to_owned(),
                },
            }),
        }
    }

    pub fn authorize_exec(audience: Audience, ticks: Option<&[&str]>) -> Result<MachineAccess, MachineAccessError> {
        let actual = access_of_ticks(audience, ticks);
        match actual {
            MachineAccess::Use => Ok(actual),
            MachineAccess::None | MachineAccess::Read => Err(MachineAccessError::AccessDenied {
                required: MachineAccess::Use,
                actual,
                denial: MachineDenial {
                    text: "caller lacks work/use access to run commands or proxy traffic on this machine".to_owned(),
                    message_key: "machine.access.work_denied".to_owned(),
                },
            }),
        }
    }

    pub fn authorize_http_proxy(
        audience: Audience,
        ticks: Option<&[&str]>,
    ) -> Result<MachineAccess, MachineAccessError> {
        Self::authorize_exec(audience, ticks)
    }

    pub fn authorize_pty(audience: Audience, ticks: Option<&[&str]>) -> Result<MachineAccess, MachineAccessError> {
        Self::authorize_exec(audience, ticks)
    }

    pub fn check_access(actual: MachineAccess, required: MachineAccess) -> Result<(), MachineDenial> {
        let allowed = match required {
            MachineAccess::None => true,
            MachineAccess::Read => matches!(actual, MachineAccess::Read | MachineAccess::Use),
            MachineAccess::Use => matches!(actual, MachineAccess::Use),
        };
        if allowed {
            Ok(())
        } else {
            Err(MachineDenial {
                text: format!("machine access {required:?} denied (actual {actual:?})"),
                message_key: match required {
                    MachineAccess::Use => "machine.access.work_denied".to_owned(),
                    MachineAccess::Read => "machine.access.read_denied".to_owned(),
                    MachineAccess::None => "machine.access.denied".to_owned(),
                },
            })
        }
    }
}

/// Machine directory row ordered deterministically by `(sort_name, machine_id)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineRow {
    pub machine_id: MachineId,
    pub kind: String,
    pub title: String,
    pub sort_name: String,
    pub platform: MachinePlatform,
    pub status: MachineStatus,
    pub access: MachineAccess,
}

impl MachineRow {
    pub fn this_device(
        machine_id: MachineId,
        platform: MachinePlatform,
        status: MachineStatus,
        access: MachineAccess,
    ) -> Self {
        Self {
            machine_id,
            kind: THIS_DEVICE_KIND.to_owned(),
            title: THIS_DEVICE_LABEL.to_owned(),
            sort_name: THIS_DEVICE_LABEL.to_ascii_lowercase(),
            platform,
            status,
            access,
        }
    }
}

impl Ord for MachineRow {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sort_name
            .cmp(&other.sort_name)
            .then_with(|| self.machine_id.as_str().cmp(other.machine_id.as_str()))
    }
}

impl PartialOrd for MachineRow {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_row_orders_by_sort_name_then_id() {
        let Ok(id_b) = MachineId::try_from("b-machine") else {
            return;
        };
        let Ok(id_a) = MachineId::try_from("a-machine") else {
            return;
        };
        let a = MachineRow::this_device(id_b, MachinePlatform::Posix, MachineStatus::Online, MachineAccess::Use);
        let b = MachineRow::this_device(id_a, MachinePlatform::Posix, MachineStatus::Online, MachineAccess::Use);
        assert_eq!(b.partial_cmp(&a), Some(Ordering::Less));
    }
}
