//! [`ReadyCheck`] for an app built with UniFFI (features `uniffi` and `mirror`, native
//! targets): the TV app's native module makes a [`ReadyHandle`] from its server copy
//! (a `ServerCopy` does not cross UniFFI) before playing a virtual library's media,
//! and hears its changes through a [`ReadyListener`] it implements. As
//! [`SourcesHandle`](crate::app::sources::SourcesHandle): async calls run on the
//! copy's runtime, the listener is called one call at a time with the view then, and
//! [`ReadyHandle::stop`] stops it at once. Its app has no browser to pass a check in:
//! Verify shows, not usable ([`PlayReadiness::without_browser`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{mpsc, oneshot};

use super::{PlayReadiness, ReadyCheck};
use crate::app::ServerCopy;
use crate::app::sources::SourcesError;
use crate::mirror::runtime::{Task, spawn};

/// Told each change of a media's readiness, implemented by the app: the view to show.
/// Called from the copy's runtime, one call at a time. An error it gives back is
/// ignored.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait ReadyListener: Send + Sync {
    async fn on_change(&self, view: PlayReadiness) -> Result<(), SourcesError>;
}

/// A media's readiness before it plays, for an app built with UniFFI.
#[derive(uniffi::Object)]
pub struct ReadyHandle {
    /// Taken by [`Self::stop`]. Its lock is never held across an await.
    check: Mutex<Option<Arc<ReadyCheck>>>,
    runtime: Arc<dyn crate::mirror::Runtime>,
    delivery: Task,
}

impl Drop for ReadyHandle {
    fn drop(&mut self) {
        self.delivery.abort();
    }
}

impl ReadyHandle {
    /// Follows the readiness of `media` in `library` of `copy` ([`ReadyCheck::new`]);
    /// `listener` hears each change. From any thread.
    pub fn new(
        copy: ServerCopy,
        library: &str,
        media: &str,
        play_another: bool,
        listener: Arc<dyn ReadyListener>,
    ) -> Arc<ReadyHandle> {
        let runtime = copy.runtime();
        let (changed, mut changes) = mpsc::unbounded_channel::<()>();
        let check = Arc::new(ReadyCheck::new(
            copy,
            library,
            media,
            play_another,
            move || {
                let _ = changed.send(());
            },
        ));
        let weak = Arc::downgrade(&check);
        let delivery = spawn(
            runtime.as_ref(),
            Box::pin(async move {
                while changes.recv().await.is_some() {
                    while changes.try_recv().is_ok() {}
                    let Some(check) = weak.upgrade() else {
                        return;
                    };
                    let view = check.view().without_browser();
                    drop(check);
                    let _ = listener.on_change(view).await;
                }
            }),
        );
        Arc::new(ReadyHandle {
            check: Mutex::new(Some(check)),
            runtime,
            delivery,
        })
    }

    fn check(&self) -> Option<Arc<ReadyCheck>> {
        lock(&self.check).clone()
    }

    /// Runs `work` on the copy's runtime and waits for its end, from any executor. The
    /// work goes on if the app stops waiting (a preparation asked stays asked).
    async fn run<F>(&self, work: impl FnOnce(Arc<ReadyCheck>) -> F) -> PlayReadiness
    where
        F: Future<Output = PlayReadiness> + Send + 'static,
    {
        let Some(check) = self.check() else {
            return PlayReadiness::default();
        };
        let (done, answer) = oneshot::channel();
        let work = work(check);
        spawn(
            self.runtime.as_ref(),
            Box::pin(async move {
                let _ = done.send(work.await);
            }),
        );
        answer.await.unwrap_or_default().without_browser()
    }
}

#[uniffi::export]
impl ReadyHandle {
    /// Where the media stands, as last known ([`ReadyCheck::view`]).
    pub fn view(&self) -> PlayReadiness {
        (self.check())
            .map(|check| check.view().without_browser())
            .unwrap_or_default()
    }

    /// Asks whether the media plays now ([`ReadyCheck::check`]): the new view.
    pub async fn check_now(&self) -> PlayReadiness {
        self.run(|check| async move { check.check().await }).await
    }

    /// Prepare, the user's choice ([`ReadyCheck::prepare`]): the new view; its
    /// progress follows through the listener.
    pub async fn prepare(&self) -> PlayReadiness {
        self.run(|check| async move { check.prepare().await }).await
    }

    /// Stops following (the app leaves): later calls do nothing.
    pub fn stop(&self) {
        self.delivery.abort();
        if let Some(check) = lock(&self.check).take() {
            check.stop();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
