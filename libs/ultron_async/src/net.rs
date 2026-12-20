//! Non-blocking TCP streams and listeners over the reactor.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;

use linux_shim::fd;

use crate::reactor::{Direction, Readiness};

/// Non-blocking TCP stream driven by the shared reactor.
///
/// The TCP handshake itself uses the blocking std call: it is near
/// instantaneous on loopback, and every read and write afterwards is
/// reactor-driven non-blocking IO.
pub struct AsyncTcpStream {
    stream: TcpStream,
    handle: i32,
}

impl AsyncTcpStream {
    /// Connects to `address`, then registers the socket with the reactor.
    pub async fn connect(address: SocketAddr) -> io::Result<AsyncTcpStream> {
        let stream = TcpStream::connect(address)?;
        fd::set_nonblocking(stream.as_raw_fd())?;
        let handle = stream.as_raw_fd();
        crate::reactor::Reactor::shared().register(handle);

        Ok(AsyncTcpStream { stream, handle })
    }

    /// Reads available bytes; `Ok(0)` means end of stream.
    pub async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match fd::read_bytes(self.handle, buffer) {
                Ok(count) => return Ok(count),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }

            Readiness::new(self.handle, Direction::Read).await;
        }
    }

    /// Writes all of `payload`, awaiting writability between chunks.
    pub async fn write_all(&self, payload: &[u8]) -> io::Result<()> {
        let mut sent = 0;
        while sent < payload.len() {
            match fd::write_bytes(self.handle, &payload[sent..]) {
                Ok(count) => sent += count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }

            if sent < payload.len() {
                Readiness::new(self.handle, Direction::Write).await;
            }
        }

        Ok(())
    }

    /// Reads until the buffer is full or the stream ends.
    pub async fn read_exact(&self, buffer: &mut [u8]) -> io::Result<()> {
        let mut filled = 0;
        while filled < buffer.len() {
            let chunk = self.read(&mut buffer[filled..]).await?;
            if chunk == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "async stream closed before buffer filled",
                ));
            }
            filled += chunk;
        }

        Ok(())
    }

    /// Shuts down both halves of the stream.
    pub fn shutdown(&self) -> io::Result<()> {
        self.stream.shutdown(std::net::Shutdown::Both)
    }

    /// The remote address this stream is connected to.
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.stream.peer_addr()
    }
}

impl Drop for AsyncTcpStream {
    fn drop(&mut self) {
        crate::reactor::Reactor::shared().unregister(self.handle);
    }
}

/// Non-blocking TCP listener driven by the shared reactor.
pub struct AsyncTcpListener {
    listener: TcpListener,
    handle: i32,
}

impl AsyncTcpListener {
    /// Binds `address` and configures the socket non-blocking.
    pub fn bind(address: SocketAddr) -> io::Result<AsyncTcpListener> {
        let listener = TcpListener::bind(address)?;
        fd::set_nonblocking(listener.as_raw_fd())?;
        let handle = listener.as_raw_fd();
        crate::reactor::Reactor::shared().register(handle);

        Ok(AsyncTcpListener { listener, handle })
    }

    /// Awaits the next inbound connection.
    pub async fn accept(&self) -> io::Result<AsyncTcpStream> {
        loop {
            match self.listener.accept() {
                Ok((stream, _address)) => {
                    fd::set_nonblocking(stream.as_raw_fd())?;
                    let handle = stream.as_raw_fd();
                    crate::reactor::Reactor::shared().register(handle);
                    return Ok(AsyncTcpStream { stream, handle });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }

            Readiness::new(self.handle, Direction::Read).await;
        }
    }

    /// The address this listener bound.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

impl Drop for AsyncTcpListener {
    fn drop(&mut self) {
        crate::reactor::Reactor::shared().unregister(self.handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_streams_echo_round_trip() {
        let server = AsyncTcpListener::bind(
            "127.0.0.1:0".parse().expect("loopback address parses"),
        )
        .expect("bind loopback");
        let address = server.local_addr().expect("local address");

        let received = crate::runtime::block_on(async {
            let client = AsyncTcpStream::connect(address).await.expect("connect");

            let server_task = crate::spawn(async move {
                let connection = server.accept().await.expect("accept");
                let mut buffer = [0u8; 16];
                let count = connection.read(&mut buffer).await.expect("server read");
                connection.write_all(&buffer[..count]).await.expect("echo");
                buffer[..count].to_vec()
            });

            client.write_all(b"ping").await.expect("client write");
            let mut buffer = [0u8; 16];
            let count = client.read(&mut buffer).await.expect("client read");
            assert_eq!(&buffer[..count], b"ping");

            server_task.await.expect("server task")
        });
        assert_eq!(received, b"ping".to_vec());
    }
}
