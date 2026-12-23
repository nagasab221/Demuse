//! One connection: claims blocks, fetches them, decrypts and writes them.

use super::blocks::{Claim, BLOCK};
use super::*;
use crate::mega::api::ApiError;
use crate::net::{Conn, Scheme};

/// A connection slower than this is dropped when there are better ones.
const CRAWL: f64 = 8.0 * 1024.0;

/// Gives the connection's slot back however the worker ends.
struct Slot<'a>(&'a Engine, Route);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        match self.1 {
            Route::Direct => g.direct.conns -= 1,
            Route::Proxy(a) => {
                g.proxy_conns -= 1;
                g.mega.pool.release(&a);
            }
        }
    }
}

/// Gives unfinished blocks back however the fetch ends.
struct Held<'a>(&'a Transfer, u64);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.blocks.lock().unwrap_or_else(|p| p.into_inner()).release(self.1);
        self.0.workers.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Engine {
    pub(super) fn work(&self, route: Route) {
        let _slot = Slot(self, route);
        let mut conn: Option<Conn> = None;
        // How many blocks this connection manages in about 20 seconds.
        let mut stride = match route {
            Route::Direct => 16,
            Route::Proxy(_) => 2,
        };
        while let Some((t, claim, count)) = self.next_claim(route, stride) {
            let held = Held(&t, claim.id);
            let began = Instant::now();
            let mut got = 0;
            let end = self.fetch(&t, claim, route, &mut conn, count.as_deref(), &mut got);
            drop(held);
            if got > 0 {
                let per_sec = got as f64 / began.elapsed().as_secs_f64().max(0.05);
                stride = ((per_sec * 20.0 / BLOCK as f64) as usize).clamp(1, 32);
            }
            if !matches!(end, End::Ok) {
                conn = None;
            }
            if !self.judge(route, &t, end) {
                break;
            }
        }
    }

    /// The next run of blocks for a connection on `route`, from whichever
    /// running file has the fewest connections; those with high priority first.
    #[allow(clippy::type_complexity)]
    fn next_claim(&self, route: Route, stride: usize) -> Option<(Arc<Transfer>, Claim, Option<Arc<AtomicU64>>)> {
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        let g = self.lock();
        let count = match route {
            Route::Direct if direct_open(&g) && g.direct.conns <= direct_most(&g).max(1) => None,
            Route::Proxy(a) if proxies_open(&g) && g.proxy_conns <= proxies_most(&g) && g.mega.pool.usable(&a) => Some(g.mega.pool.get(&a)?.bytes.clone()),
            _ => return None,
        };
        let now = Instant::now();
        let mut open: Vec<(bool, &Arc<Transfer>)> =
            g.items.iter().filter(|i| i.e.status == Status::Active).filter_map(|i| Some((i.e.high, i.run.as_ref()?))).filter(|(_, t)| !t.held(now)).collect();
        open.sort_by_key(|(high, t)| (!high, t.workers.load(Ordering::Relaxed)));
        open.into_iter().find_map(|(_, t)| {
            let c = t.blocks.lock().unwrap().claim(stride, now)?;
            t.workers.fetch_add(1, Ordering::Relaxed);
            Some((t.clone(), c, count.clone()))
        })
    }

    fn fetch(&self, t: &Transfer, claim: Claim, route: Route, conn: &mut Option<Conn>, count: Option<&AtomicU64>, got: &mut u64) -> End {
        let url = match t.url(&self.api) {
            Ok(u) => u,
            Err(ApiError::Cancelled) => return End::Cancelled,
            Err(e) => return End::Api(e),
        };
        let via = match route {
            Route::Direct => None,
            Route::Proxy(a) => Some(a),
        };
        let p = Patience {
            cancel: &t.cancel,
            connect: Duration::from_secs(10),
            // The proxies that last are often slow to start.
            stall: Duration::from_secs(if via.is_some() { 30 } else { 20 }),
        };
        if !conn.as_ref().is_some_and(|c| c.fits(&url) && (via.is_some() || c.current())) {
            *conn = match Conn::open(&url, via, p) {
                Ok(c) => Some(c),
                Err(e) => return e.into(),
            };
        }
        let c = conn.as_mut().expect("just opened");
        let from = claim.start as u64 * BLOCK + claim.had;
        let to = (claim.end as u64 * BLOCK).min(t.size);
        let head = match c.request("GET", &format!("{}/{}-{}", url.path, from, to - 1), None, p) {
            Ok(h) => h,
            Err(e) => return e.into(),
        };
        match head.status {
            200 | 206 if head.length == Some(to - from) => {}
            200 | 206 => return End::Net,
            509 => return End::Limited(head.time_left),
            s => {
                t.forget_url(&url);
                return End::Refused(s);
            }
        }

        let began = Instant::now();
        let mut buf = vec![0u8; BLOCK as usize];
        for b in claim.start..claim.end {
            let pos = b as u64 * BLOCK;
            let n = BLOCK.min(t.size - pos) as usize;
            let had = if b == claim.start { claim.had as usize } else { 0 };
            let mut at = had;
            // What there is of it when this breaks off.
            let mut end = None;
            while at < n {
                let upto = n.min(at + self.limiter.step());
                match c.read_body(&mut buf[at..upto], p) {
                    Ok(k) => {
                        at += k;
                        *got += k as u64;
                        t.blocks.lock().unwrap().came(claim.id, at as u64);
                        t.received.fetch_add(k as u64, Ordering::Relaxed);
                        self.received.fetch_add(k as u64, Ordering::Relaxed);
                        if let Some(n) = count {
                            n.fetch_add(k as u64, Ordering::Relaxed);
                        }
                        if !c.backlog() {
                            self.limiter.pay(k, &t.cancel);
                        }
                        // One is enough to crawl, and more would starve.
                        if self.limiter.snail() && t.workers.load(Ordering::Relaxed) > 1 {
                            end = Some(End::Cancelled);
                            break;
                        }
                    }
                    Err(e) => {
                        end = Some(e.into());
                        break;
                    }
                }
                // Reads only notice this while they wait; data that keeps
                // coming would otherwise run on after a pause.
                if t.cancel.load(Ordering::Relaxed) {
                    end = Some(End::Cancelled);
                    break;
                }
                let secs = began.elapsed().as_secs_f64();
                if via.is_some() && secs > 15.0 && *got as f64 / secs < CRAWL && !self.limiter.on() && self.have_better() {
                    end = Some(End::Slow);
                    break;
                }
            }
            if at == had {
                return end.expect("nothing came");
            }
            if let Some(a) = via.filter(|a| a.scheme == Scheme::Plain) {
                t.unsure.lock().unwrap().insert(a);
            }
            t.key.apply(pos + had as u64, &mut buf[had..at]);
            if let Err(e) = t.file.write_all_at(&buf[had..at], pos + had as u64) {
                return End::Disk(disk_error(&e, Path::new("")));
            }
            t.trouble.store(0, Ordering::Relaxed);
            t.dirty.store(true, Ordering::Relaxed);
            if at < n {
                t.blocks.lock().unwrap().keep(claim.id, at as u64);
                return end.expect("it broke off");
            }
            let on = t.blocks.lock().unwrap().finish(claim.id, b, Instant::now());
            if let Some(a) = via.filter(|_| b == claim.start) {
                self.lock().mega.pool.delivered(&a);
            }
            if let Some(e) = end {
                return e;
            }
            if !on {
                if b + 1 < claim.end {
                    // Another connection took the rest; this response is moot.
                    *conn = None;
                }
                break;
            }
        }
        End::Ok
    }

    fn have_better(&self) -> bool {
        self.lock().mega.pool.count(State::Good) >= 3
    }

    /// Learns from how a fetch ended. Returns whether the worker carries on.
    fn judge(&self, route: Route, t: &Transfer, end: End) -> bool {
        let now = Instant::now();
        let mut g = self.lock();
        match end {
            End::Ok => {
                g.misses = 0;
                match route {
                    Route::Direct => g.direct.fails = 0,
                    Route::Proxy(a) => g.mega.pool.succeeded(&a),
                }
                true
            }
            End::Cancelled => true, // another file may want this connection
            End::Limited(left) => {
                match route {
                    Route::Direct => g.direct.limited(left),
                    Route::Proxy(a) => g.mega.pool.add_limited(a, left, now),
                }
                false
            }
            End::Net | End::Slow | End::Forged => {
                g.misses += 1;
                match route {
                    Route::Proxy(a) if matches!(end, End::Forged) => g.distrust(&a),
                    Route::Direct => {
                        g.direct.fails += 1;
                        if g.direct.fails > 3 {
                            g.direct.backoff = Some(now + Duration::from_secs(1 << (g.direct.fails - 3).min(4)));
                        }
                    }
                    Route::Proxy(a) => g.mega.pool.failed(&a, now),
                }
                false
            }
            End::Refused(code) => {
                let n = t.trouble.fetch_add(1, Ordering::Relaxed);
                if n >= 40 {
                    give_up(&mut g, t, format!("MEGA keeps refusing this file (error {code})"));
                } else {
                    t.hold_for(Duration::from_secs((n as u64 / 4).min(8)));
                }
                false
            }
            End::Api(ApiError::Permanent(e)) => {
                give_up(&mut g, t, e);
                true
            }
            End::Api(_) => {
                g.misses += 2;
                t.hold_for(Duration::from_secs(5));
                false
            }
            End::Disk(e) => {
                give_up(&mut g, t, e);
                false
            }
        }
    }
}

fn give_up(g: &mut Inner, t: &Transfer, why: String) {
    if let Some(it) = g.items.iter_mut().find(|i| i.e.id == t.id && i.e.status == Status::Active) {
        g.closing.extend(stop_run(it));
        it.e.status = Status::Failed;
        it.e.error = Some(why);
        g.save_queue = true;
    }
}
