//! Home Assistant reachability check (TCP connection, no TLS stack).

use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use url::Url;

const TIMEOUT: Duration = Duration::from_secs(3);

/// True if the host:port of `url` accepts a TCP connection.
/// Can block several seconds (DNS, one timeout per address).
pub fn is_reachable(url: &Url) -> bool {
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return false;
    };
    let Ok(addrs) = (host, port).to_socket_addrs() else { return false };
    addrs.into_iter().any(|addr| TcpStream::connect_timeout(&addr, TIMEOUT).is_ok())
}

/// Non-blocking check: runs in a background thread, one at a time, so a slow
/// DNS or an unreachable host never delays the supervision loop.
#[derive(Default)]
pub struct Probe {
    pending: Option<Receiver<bool>>,
}

impl Probe {
    /// Result of the previous check if it has finished (then starts the next
    /// one), `None` while it is still running.
    pub fn poll(&mut self, url: &Url) -> Option<bool> {
        let result = match &self.pending {
            Some(rx) => match rx.try_recv() {
                Ok(reachable) => Some(reachable),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => None,
            },
            None => None,
        };
        let (tx, rx) = mpsc::channel();
        let url = url.clone();
        std::thread::spawn(move || {
            let _ = tx.send(is_reachable(&url));
        });
        self.pending = Some(rx);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_without_host_is_unreachable() {
        assert!(!is_reachable(&Url::parse("data:text/plain,x").unwrap()));
    }

    #[test]
    fn probe_reports_on_the_next_poll() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port())).unwrap();
        let mut probe = Probe::default();
        assert_eq!(probe.poll(&url), None);
        let result = (0..100).find_map(|_| {
            std::thread::sleep(Duration::from_millis(20));
            probe.poll(&url)
        });
        assert_eq!(result, Some(true));
    }
}
