//! Keep SOC requests nonblocking. An idle client waits on its own thread
//! while the UI and other clients continue using the shared SOC session.
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Socket {
    raw: Arc<TcpStream>,
    read: Option<Duration>,
    write: Option<Duration>,
}

impl Socket {
    pub fn new(raw: TcpStream) -> io::Result<Self> {
        raw.set_nonblocking(true)?;
        Ok(Self {
            raw: Arc::new(raw),
            read: None,
            write: None,
        })
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(self.clone())
    }
    pub fn shutdown(&self, how: std::net::Shutdown) -> io::Result<()> {
        self.raw.shutdown(how)
    }
    pub fn set_read_timeout(&mut self, t: Option<Duration>) -> io::Result<()> {
        self.read = t;
        Ok(())
    }
    pub fn set_write_timeout(&mut self, t: Option<Duration>) -> io::Result<()> {
        self.write = t;
        Ok(())
    }

    fn transfer(
        &self,
        timeout: Option<Duration>,
        mut op: impl FnMut(&TcpStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        let until = timeout.map(|t| Instant::now() + t);
        loop {
            match op(&self.raw) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }
            let retry = Duration::from_millis(10);
            let pause = match until {
                Some(t) => {
                    let delay = t.saturating_duration_since(Instant::now());
                    if delay.is_zero() {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    delay.min(retry)
                }
                None => retry,
            };
            std::thread::sleep(pause);
        }
    }
}
impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.transfer(self.read, |mut stream| stream.read(buf))
    }
}
impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.transfer(self.write, |mut stream| stream.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
