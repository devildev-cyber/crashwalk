//! A loopback port whose connections all end with the delivery they belong to.

use std::future::Future;
use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};

/// A listening proxy. Dropping it closes the port and every connection.
#[derive(Debug)]
pub struct ProxyHandle {
    port: u16,
    stop: Option<oneshot::Sender<Duration>>,
    task: JoinHandle<()>,
}

impl ProxyHandle {
    /// Listen on a free port. `serve` handles one connection; connections are numbered from 1.
    pub(crate) async fn start<F, S>(serve: S) -> io::Result<ProxyHandle>
    where
        F: Future<Output = ()> + Send + 'static,
        S: Fn(TcpStream, usize) -> F + Send + 'static,
    {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let (stop, mut stopped) = oneshot::channel::<Duration>();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            let mut count = 0;
            let grace = loop {
                tokio::select! {
                    grace = &mut stopped => break grace.unwrap_or_default(),
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            count += 1;
                            connections.spawn(serve(stream, count));
                        }
                        // Out of file descriptors, for example. Give others a chance to finish.
                        Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                    },
                    Some(_) = connections.join_next() => {}
                }
            };
            drop(listener);
            let _ = tokio::time::timeout(grace, async { while connections.join_next().await.is_some() {} }).await;
            // Dropping the set closes what is left.
        });
        Ok(ProxyHandle { port, stop: Some(stop), task })
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stop accepting and let open connections end on their own for up to `grace`.
    pub async fn finish(mut self, grace: Duration) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(grace);
        }
        let _ = (&mut self.task).await;
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}
