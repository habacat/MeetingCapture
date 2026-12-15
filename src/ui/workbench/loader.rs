//! Single-flight background reads. Only the newest waiting request is kept.
//! Replacing the caller's private receiver also discards any in-flight result.
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use eframe::egui::Context;

type Request<I, O> = (I, Sender<O>);

pub(super) struct Latest<I, O> {
    tx: Sender<Request<I, O>>,
    waiting: Receiver<Request<I, O>>,
}

impl<I: Send + 'static, O: Send + 'static> Latest<I, O> {
    pub fn new(
        ctx: Context,
        name: &str,
        load: impl Fn(I) -> O + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, waiting) = bounded::<Request<I, O>>(1);
        let rx = waiting.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for (input, reply) in rx {
                    if reply.try_send(load(input)).is_ok() {
                        ctx.request_repaint();
                    }
                }
            })?;
        Ok(Self { tx, waiting })
    }

    pub fn submit(&mut self, input: I) -> Receiver<O> {
        let (reply, rx) = bounded(1);
        if let Err(TrySendError::Full(job)) = self.tx.try_send((input, reply)) {
            self.cancel();
            let _ = self.tx.try_send(job);
        }
        rx
    }

    pub fn cancel(&mut self) {
        let _ = self.waiting.try_recv();
    }
}

impl<I, O> Drop for Latest<I, O> {
    fn drop(&mut self) {
        let _ = self.waiting.try_recv();
    }
}

#[test]
fn latest_replaces_waiting_job_while_worker_is_busy() {
    use std::time::Duration;
    let (started_tx, started) = bounded(3);
    let (release, wait) = bounded(1);
    let mut loader = Latest::new(Context::default(), "test-loader", move |i| {
        started_tx.send(i).unwrap();
        if i == 1 {
            wait.recv().unwrap();
        }
        i
    })
    .unwrap();
    let timeout = Duration::from_secs(5);
    let obsolete = loader.submit(1);
    assert_eq!(started.recv_timeout(timeout).unwrap(), 1);
    let replaced = loader.submit(2);
    let latest = loader.submit(3);
    assert!(matches!(
        replaced.try_recv(),
        Err(crossbeam_channel::TryRecvError::Disconnected)
    ));
    drop(obsolete);
    release.send(()).unwrap();
    assert_eq!(latest.recv_timeout(timeout).unwrap(), 3);
    assert_eq!(started.recv_timeout(timeout).unwrap(), 3);
}
