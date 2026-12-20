//! errno capture and mapping onto [`std::io::ErrorKind`].

use std::io;

use crate::sys;

/// A captured glibc errno value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Errno(pub i32);

impl Errno {
    /// Captures the thread-local errno left by the most recent syscall.
    pub fn last() -> Errno {
        Errno(unsafe { *sys::__errno_location() })
    }

    /// Builds an IO error carrying this errno as its raw OS error.
    pub fn into_io(self, context: &str) -> io::Error {
        io::Error::new(self.kind(), format!("{context}: errno {}", self.0))
    }

    /// Maps the errno onto the closest [`io::ErrorKind`].
    pub fn kind(self) -> io::ErrorKind {
        match self.0 {
            1 => io::ErrorKind::PermissionDenied,
            2 => io::ErrorKind::NotFound,
            4 => io::ErrorKind::Interrupted,
            11 => io::ErrorKind::WouldBlock,
            13 => io::ErrorKind::PermissionDenied,
            16 => io::ErrorKind::ResourceBusy,
            17 => io::ErrorKind::AlreadyExists,
            22 => io::ErrorKind::InvalidInput,
            32 => io::ErrorKind::BrokenPipe,
            104 => io::ErrorKind::ConnectionReset,
            110 => io::ErrorKind::TimedOut,
            111 => io::ErrorKind::ConnectionRefused,
            _ => io::ErrorKind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_errno_values() {
        assert_eq!(Errno(11).kind(), io::ErrorKind::WouldBlock);
        assert_eq!(Errno(2).kind(), io::ErrorKind::NotFound);
        assert_eq!(Errno(111).kind(), io::ErrorKind::ConnectionRefused);
        assert_eq!(Errno(9999).kind(), io::ErrorKind::Other);
    }
}
