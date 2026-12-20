//! Raw descriptor helpers shared by the reactor and the async net layer.

use std::io;

use crate::errno::Errno;
use crate::sys;

/// Marks a descriptor non-blocking.
pub fn set_nonblocking(handle: i32) -> io::Result<()> {
    // SAFETY: fcntl on a raw descriptor is an auditable syscall; the
    // variadic argument for F_GETFL/F_SETFL is documented as c_int.
    let flags = unsafe { sys::fcntl(handle, sys::F_GETFL, 0) };
    if flags < 0 {
        return Err(Errno::last().into_io("fcntl F_GETFL"));
    }
    let wanted = flags | sys::O_NONBLOCK;
    // SAFETY: same audited call with an integer flag word.
    let result = unsafe { sys::fcntl(handle, sys::F_SETFL, wanted) };
    if result < 0 {
        return Err(Errno::last().into_io("fcntl F_SETFL"));
    }
    Ok(())
}

/// Reads up to `buffer.len()` bytes; a zero-length result means EOF.
pub fn read_bytes(handle: i32, buffer: &mut [u8]) -> io::Result<usize> {
    if buffer.is_empty() {
        return Ok(0);
    }
    // SAFETY: read writes at most buffer.len() bytes into the slice.
    let count = unsafe {
        sys::read(handle, buffer.as_mut_ptr().cast(), buffer.len())
    };
    if count < 0 {
        return Err(Errno::last().into_io("read"));
    }
    Ok(count as usize)
}

/// Writes bytes from `buffer`, returning how many were accepted.
pub fn write_bytes(handle: i32, buffer: &[u8]) -> io::Result<usize> {
    if buffer.is_empty() {
        return Ok(0);
    }
    // SAFETY: write reads at most buffer.len() bytes from the slice.
    let count = unsafe {
        sys::write(handle, buffer.as_ptr().cast(), buffer.len())
    };
    if count < 0 {
        return Err(Errno::last().into_io("write"));
    }
    Ok(count as usize)
}

/// Reads exactly 8 bytes; used to drain eventfd and timerfd counters.
pub fn read_counter(handle: i32) -> io::Result<u64> {
    let mut counter = [0u8; 8];
    let mut filled = 0;
    while filled < counter.len() {
        let chunk = read_bytes(handle, &mut counter[filled..])?;
        if chunk == 0 {
            break;
        }
        filled += chunk;
    }
    Ok(u64::from_ne_bytes(counter))
}

/// Reports the pending socket error after a non-blocking connect.
pub fn socket_error(handle: i32) -> io::Result<()> {
    let mut code: i32 = 0;
    let mut length = std::mem::size_of::<i32>() as u32;
    // SAFETY: getsockopt writes one int into a stack slot; the length
    // pointer is initialized to that slot's size.
    let result = unsafe {
        sys::getsockopt(
            handle,
            sys::SOL_SOCKET,
            sys::SO_ERROR,
            (&mut code as *mut i32).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(Errno::last().into_io("getsockopt SO_ERROR"));
    }
    if code == 0 {
        return Ok(());
    }
    Err(Errno(code).into_io("connect"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_read_write_round_trip_via_pipe() {
        let mut pipes = [0i32; 2];
        // SAFETY: pipe2 fills a two-int array; no descriptor escapes.
        let made = unsafe { sys::pipe2(pipes.as_mut_ptr(), sys::O_CLOEXEC) };
        assert_eq!(made, 0, "pipe2 must succeed");

        let payload = b"ultron";
        let written = write_bytes(pipes[1], payload).unwrap();
        assert_eq!(written, payload.len());

        let mut buffer = [0u8; 8];
        let read = read_bytes(pipes[0], &mut buffer).unwrap();
        assert_eq!(&buffer[..read], payload);

        // SAFETY: closing descriptors we own; double-close is impossible
        // because each handle is closed exactly once.
        unsafe {
            sys::close(pipes[0]);
            sys::close(pipes[1]);
        }
    }

    #[test]
    fn nonblocking_pipe_reports_would_block() {
        let mut pipes = [0i32; 2];
        // SAFETY: pipe2 fills a two-int array.
        let made = unsafe { sys::pipe2(pipes.as_mut_ptr(), sys::O_CLOEXEC) };
        assert_eq!(made, 0);

        set_nonblocking(pipes[0]).unwrap();
        let mut buffer = [0u8; 8];
        let blocked = read_bytes(pipes[0], &mut buffer).unwrap_err();
        assert_eq!(blocked.kind(), std::io::ErrorKind::WouldBlock);

        // SAFETY: closing descriptors we own.
        unsafe {
            sys::close(pipes[0]);
            sys::close(pipes[1]);
        }
    }
}
