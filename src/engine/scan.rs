//! A quick first look at thousands of addresses: which ones accept a
//! connection at all? Most entries on public proxy lists are dead, and a dead
//! one costs a thread several seconds. Here one thread waits on hundreds at
//! once, so only the living go on to a real test.
//! How fast it goes is up to the caller; see `pace`.

use crate::net::ProxyAddr;
use crate::sys::dial::{self, Call};
use std::time::{Duration, Instant};

/// Calls `answer(address, alive)` for each address `next` gives, in no fixed
/// order, until there are no more. `pace` is asked all the time how many more connections may
/// start; `None` ends the scan.
pub(super) fn scan(mut next: impl FnMut() -> Option<ProxyAddr>, at_once: usize, timeout: Duration, mut pace: impl FnMut() -> Option<usize>, mut answer: impl FnMut(ProxyAddr, bool)) {
    let mut waiting: Vec<(Call, ProxyAddr, Instant)> = Vec::new();
    let mut more_to_come = true;
    loop {
        let Some(more) = pace() else { return };
        for _ in 0..at_once.saturating_sub(waiting.len()).min(more) {
            let Some(a) = next() else {
                more_to_come = false;
                break;
            };
            match dial::begin(a.addr) {
                Some(fd) => waiting.push((fd, a, Instant::now())),
                None => answer(a, false),
            }
        }
        if waiting.is_empty() && !more_to_come {
            return;
        }
        let answers = dial::poll(waiting.iter().map(|w| &w.0), 40);
        for i in (0..waiting.len()).rev() {
            let ready = answers[i];
            if !ready && waiting[i].2.elapsed() < timeout {
                continue;
            }
            let (fd, a, _) = waiting.swap_remove(i);
            answer(a, ready && dial::connected(&fd));
        }
        std::thread::sleep(Duration::from_millis(20));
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
