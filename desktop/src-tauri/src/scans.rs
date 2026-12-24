use super::{Access, Reply, blocking, locations, pairing};
use anyhow::{Result, ensure};
use orbit_core::Summary;
use orbit_index::storage;
use orbit_reader::Client;
use serde::Serialize;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, State};

#[derive(Default, Clone)]
pub struct Job {
    active: Arc<Mutex<Option<Running>>>,
}

struct Running {
    cancel: Arc<AtomicBool>,
    wake: mpsc::Sender<()>,
}

impl Job {
    pub fn cancel(&self) {
        let slot = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(job) = slot.as_ref()
            && !job.cancel.swap(true, Ordering::AcqRel)
        {
            let _ = job.wake.send(());
        }
    }

    fn start(&self) -> Result<Guard> {
        let mut slot = self.active.lock().unwrap_or_else(|p| p.into_inner());
        ensure!(slot.is_none(), "Stop the current scan first.");
        let cancel = Arc::new(AtomicBool::new(false));
        let (wake, stopped) = mpsc::channel();
        *slot = Some(Running {
            cancel: cancel.clone(),
            wake,
        });
        Ok(Guard {
            job: self.clone(),
            cancel,
            stopped,
        })
    }
}

// Stop signals the worker; only the worker relinquishes the slot after cleanup.
struct Guard {
    job: Job,
    cancel: Arc<AtomicBool>,
    stopped: mpsc::Receiver<()>,
}

impl Guard {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn approved_session<T>(
        &self,
        approve: impl FnOnce() -> bool,
        start: impl FnOnce(&AtomicBool) -> Result<T>,
    ) -> Result<T> {
        ensure!(!self.cancelled(), "Scan cancelled");
        ensure!(
            approve() && !self.cancelled(),
            "Administrator access cancelled."
        );
        start(&self.cancel)
    }

    fn wait_for_next_scan(&self, interval: Duration) -> bool {
        matches!(
            self.stopped.recv_timeout(interval),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) && !self.cancelled()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.job
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }
}

#[tauri::command]
pub fn stop(job: State<'_, Job>) {
    job.cancel();
}

#[derive(Serialize, Clone)]
struct Progress<'a> {
    volume: &'a str,
    stage: &'a str,
    count: u64,
}

fn approve_ntfs(volume: &str, watch: bool) -> bool {
    let duration = if watch {
        "The reader will stay active until you stop monitoring or exit."
    } else {
        "The reader will close when the scan finishes."
    };
    rfd::MessageDialog::new()
        .set_title("Authorize NTFS access")
        .set_description(format!(
            "Allow the Orbit reader to index {volume} as administrator?\n\n\
             The local index will include names and sizes from protected folders. {duration}\n\n\
             Windows will ask you to approve orbit-reader.exe. This preview is unsigned. Continue only if you trust this copy."
        ))
        .set_buttons(rfd::MessageButtons::OkCancel)
        .show()
        == rfd::MessageDialogResult::Ok
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn scan<R: tauri::Runtime>(
    app: AppHandle<R>,
    access: State<'_, Access>,
    job: State<'_, Job>,
    volume: String,
    fast: bool,
    force: bool,
    watch: bool,
    expected_scan: Option<i64>,
) -> Reply<Summary> {
    let access = access.inner().clone();
    // Reserve before dispatch so Stop also reaches a queued worker.
    let guard = job.start().map_err(|e| e.to_string())?;
    blocking(move || {
        ensure!(!guard.cancelled(), "Scan cancelled");
        let volume = storage::normalize(&volume)?;
        access.check(&volume)?;
        ensure!(!watch || fast, "Monitoring requires an NTFS journal.");
        ensure!(
            expected_scan.is_none() || (!watch && !force),
            "Requests permit a single refresh only."
        );
        let mut session = if fast {
            ensure!(
                locations::drives()
                    .iter()
                    .any(|d| d.volume == volume && d.ntfs),
                "Select a local NTFS drive."
            );
            orbit_reader::require_unprivileged()?;
            let verified = pairing::verify_reader()?;
            let selected = Client::prepare(&volume)?;
            // Refuse unsafe storage before showing the native dialog or requesting UAC.
            // The engine repeats these checks for each monitoring pass.
            storage::prepare_private_index(&volume)?;
            Some(guard.approved_session(
                || approve_ntfs(&volume, watch),
                |cancel| selected.start(verified, cancel),
            )?)
        } else {
            None
        };
        let mut progress = |stage: &str, count| {
            let _ = app.emit(
                "scan-progress",
                Progress {
                    volume: &volume,
                    stage,
                    count,
                },
            );
        };
        let mut first = true;
        loop {
            ensure!(!guard.cancelled(), "Scan cancelled");
            let result = orbit_engine::scan_if_current(
                &volume,
                fast,
                force && first,
                expected_scan,
                &guard.cancel,
                &mut progress,
                session.as_mut(),
            )?;
            first = false;
            let _ = app.emit("scan-updated", &result);
            if !watch || !result.journal || result.estimated || guard.cancelled() {
                return Ok(result);
            }
            progress("Monitoring changes every minute", 0);
            if !guard.wait_for_next_scan(Duration::from_secs(60)) {
                return Ok(result);
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_stop_does_not_cancel_the_next_scan() -> Result<()> {
        let job = Job::default();
        job.cancel();
        let guard = job.start()?;
        assert!(!guard.cancelled());
        assert!(guard.wait_for_next_scan(Duration::ZERO));
        Ok(())
    }

    #[test]
    fn overlapping_attempts_cannot_replace_a_running_or_stopping_scan() -> Result<()> {
        let job = Job::default();
        let guard = job.start()?;
        let other = job.clone();
        assert!(other.start().is_err());
        assert!(!guard.cancelled());
        other.cancel();
        assert!(guard.cancelled());
        assert!(other.start().is_err());
        drop(guard);
        let next = other.start()?;
        assert!(!next.cancelled());
        Ok(())
    }

    #[test]
    fn repeated_stop_wakes_monitor_once_and_prevents_another_pass() -> Result<()> {
        let job = Job::default();
        let guard = job.start()?;
        job.cancel();
        job.cancel();
        assert_eq!(guard.stopped.try_recv(), Ok(()));
        assert_eq!(guard.stopped.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert!(!guard.wait_for_next_scan(Duration::ZERO));
        Ok(())
    }

    #[test]
    fn cancelled_worker_skips_approval_and_session_start() -> Result<()> {
        let job = Job::default();
        let guard = job.start()?;
        job.cancel();
        let result = guard.approved_session::<()>(
            || panic!("unexpected approval prompt"),
            |_| panic!("unexpected reader start"),
        );
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn denial_or_stop_during_approval_prevents_session_start() -> Result<()> {
        let job = Job::default();
        let guard = job.start()?;
        let start = |_: &AtomicBool| -> Result<()> { panic!("unexpected reader start") };
        assert!(guard.approved_session(|| false, start).is_err());
        let approve_after_stop = || {
            job.cancel();
            true
        };
        assert!(guard.approved_session(approve_after_stop, start).is_err());
        Ok(())
    }

    #[test]
    fn failed_session_start_releases_the_slot() -> Result<()> {
        fn attempt(job: &Job) -> Result<()> {
            let guard = job.start()?;
            guard.approved_session(|| true, |_| anyhow::bail!("reader failed"))
        }

        let job = Job::default();
        assert_eq!(attempt(&job).unwrap_err().to_string(), "reader failed");
        let retry = job.start()?;
        assert!(!retry.cancelled());
        Ok(())
    }
}
