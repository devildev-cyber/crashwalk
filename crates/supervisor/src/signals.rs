//! Being asked to stop.

use std::io;

use tokio::signal::unix::{signal, Signal, SignalKind};

/// Listens for the signals that ask a program to end. Create it before starting any work.
#[derive(Debug)]
pub struct Interrupts {
    signals: [(i32, &'static str, Signal); 3],
}

impl Interrupts {
    pub fn listen() -> io::Result<Interrupts> {
        Ok(Interrupts {
            signals: [
                (2, "SIGINT", signal(SignalKind::interrupt())?),
                (15, "SIGTERM", signal(SignalKind::terminate())?),
                (1, "SIGHUP", signal(SignalKind::hangup())?),
            ],
        })
    }

    /// Wait for one of them. Returns its number and name.
    pub async fn next(&mut self) -> (i32, &'static str) {
        let [(int, int_name, on_int), (term, term_name, on_term), (hup, hup_name, on_hup)] = &mut self.signals;
        tokio::select! {
            _ = on_int.recv() => (*int, int_name),
            _ = on_term.recv() => (*term, term_name),
            _ = on_hup.recv() => (*hup, hup_name),
        }
    }
}
