//! A quick first look at thousands of addresses: which ones accept a
//! connection at all? Most entries on public proxy lists are dead, and a dead
//! one costs a thread several seconds. Here one thread waits on hundreds at
//! once, so only the living go on to a real test.
//! How fast it goes is up to the caller; see `pace`.

use crate::net::ProxyAddr;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

/// Calls `answer(address, alive)` for each address `next` gives, in no fixed
/// order, until there are no more. `pace` is asked all the time how many more connections may
/// start; `None` ends the scan.
pub(super) fn scan(mut next: impl FnMut() -> Option<ProxyAddr>, at_once: usize, timeout: Duration, mut pace: impl FnMut() -> Option<usize>, mut answer: impl FnMut(ProxyAddr, bool)) {
    let mut waiting: Vec<(OwnedFd, ProxyAddr, Instant)> = Vec::new();
    let mut more_to_come = true;
    let mut polls: Vec<libc::pollfd> = Vec::new();
    loop {
        let Some(more) = pace() else { return };
        for _ in 0..at_once.saturating_sub(waiting.len()).min(more) {
            let Some(a) = next() else {
                more_to_come = false;
                break;
            };
            match begin(a.addr) {
                Some(fd) => waiting.push((fd, a, Instant::now())),
                None => answer(a, false),
            }
        }
        if waiting.is_empty() && !more_to_come {
            return;
        }
        polls.clear();
        polls.extend(waiting.iter().map(|w| libc::pollfd { fd: w.0.as_raw_fd(), events: libc::POLLOUT, revents: 0 }));
        unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, 40) };
        for i in (0..waiting.len()).rev() {
            let ready = polls[i].revents != 0;
            if !ready && waiting[i].2.elapsed() < timeout {
                continue;
            }
            let (fd, a, _) = waiting.swap_remove(i);
            answer(a, ready && connected(&fd));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Starts connecting without waiting for the result.
fn begin(addr: SocketAddr) -> Option<OwnedFd> {
    let SocketAddr::V4(v4) = addr else { return None };
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return None;
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let sa = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: v4.port().to_be(),
            sin_addr: libc::in_addr { s_addr: u32::from(*v4.ip()).to_be() },
            sin_zero: [0; 8],
        };
        let r = libc::connect(fd.as_raw_fd(), (&raw const sa).cast(), size_of::<libc::sockaddr_in>() as libc::socklen_t);
        (r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINPROGRESS)).then_some(fd)
    }
}

fn connected(fd: &OwnedFd) -> bool {
    let mut err: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut err).cast(), &mut len) };
    r == 0 && err == 0
}

/// Lets this process hold more than the usual 1024 connections and files.
pub(super) fn raise_file_limit() {
    unsafe {
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 {
            l.rlim_cur = l.rlim_max.min(8192);
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Scheme;
    use std::net::TcpListener;

    #[test]
    fn tells_the_living_from_the_dead() {
        let up = TcpListener::bind("127.0.0.1:0").unwrap();
        // Not a port that was just let go: another test may have taken it.
        let down = "127.0.0.1:1".parse().unwrap();
        let list: Vec<ProxyAddr> =
            [up.local_addr().unwrap(), down].map(|addr| ProxyAddr { scheme: Scheme::Http, addr }).to_vec();
        let mut seen = vec![];
        let mut left = list.clone().into_iter();
        scan(|| left.next(), 10, Duration::from_secs(1), || Some(1), |a, ok| seen.push((a, ok)));
        seen.sort_by_key(|s| !s.1);
        assert_eq!(seen, vec![(list[0], true), (list[1], false)]);
        scan(|| Some(list[0]), 10, Duration::from_secs(1), || None, |_, _| panic!("stopped before it began"));
    }
}
