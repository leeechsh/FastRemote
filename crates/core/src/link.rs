//! What carries a session's control connection and its file connections: a TCP connection on the
//! local network, or a stream of an engine session (`engine`).

#[cfg(not(target_arch = "wasm32"))]
use crate::engine;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::Duration;

pub enum Stream {
    /// One socket handle for all of them, not `TcpStream::try_clone`: on Windows one of those in a
    /// hundred takes its connection for not connected. Shutting that one down fails, and the other
    /// side never hears that the connection is over.
    Tcp(Arc<TcpStream>),
    #[cfg(not(target_arch = "wasm32"))]
    Engine(engine::Stream),
}

impl From<TcpStream> for Stream {
    fn from(s: TcpStream) -> Self {
        Stream::Tcp(Arc::new(s))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl From<engine::Stream> for Stream {
    fn from(s: engine::Stream) -> Self {
        Stream::Engine(s)
    }
}

impl Stream {
    pub fn try_clone(&self) -> io::Result<Stream> {
        Ok(match self {
            Stream::Tcp(s) => Stream::Tcp(s.clone()),
            #[cfg(not(target_arch = "wasm32"))]
            Stream::Engine(s) => Stream::Engine(s.clone()),
        })
    }

    /// `Read` alone is never asked for.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        match self {
            Stream::Tcp(s) => s.shutdown(how),
            #[cfg(not(target_arch = "wasm32"))]
            Stream::Engine(s) => {
                if how == Shutdown::Write { s.finish() } else { s.shutdown() }
                Ok(())
            }
        }
    }

    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        match self {
            Stream::Tcp(s) => s.set_read_timeout(t),
            #[cfg(not(target_arch = "wasm32"))]
            Stream::Engine(s) => {
                s.set_read_timeout(t);
                Ok(())
            }
        }
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        match self {
            Stream::Tcp(s) => s.set_write_timeout(t),
            #[cfg(not(target_arch = "wasm32"))]
            Stream::Engine(s) => {
                s.set_write_timeout(t);
                Ok(())
            }
        }
    }

    /// The TCP connection, for what only one of those has.
    pub fn tcp(&self) -> Option<&TcpStream> {
        match self {
            Stream::Tcp(s) => Some(s),
            #[cfg(not(target_arch = "wasm32"))]
            Stream::Engine(_) => None,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn session(&self) -> Option<&engine::Session> {
        match self {
            Stream::Tcp(_) => None,
            Stream::Engine(s) => Some(&s.session),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(s) => (&**s).read(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Stream::Engine(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(s) => (&**s).write(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Stream::Engine(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
