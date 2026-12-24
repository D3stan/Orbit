use super::{Access, Reply, blocking, locations};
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
pub struct Job(Arc<Mutex<Option<Running>>>);

struct Running {
    cancel: Arc<AtomicBool>,
    wake: mpsc::Sender<()>,
}

impl Job {
    pub fn cancel(&self) {
        if let Some(job) = &*self.0.lock().unwrap_or_else(|p| p.into_inner()) {
            job.cancel.store(true, Ordering::Release);
            let _ = job.wake.send(());
        }
    }
    fn start(&self, running: Running) -> Result<Guard> {
        let mut slot = self.0.lock().unwrap_or_else(|p| p.into_inner());
        ensure!(slot.is_none(), "Stop the current scan first.");
        *slot = Some(running);
        Ok(Guard(self.clone()))
    }
}

struct Guard(Job);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.0.lock().unwrap_or_else(|p| p.into_inner()).take();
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

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn scan(
    app: AppHandle,
    access: State<'_, Access>,
    job: State<'_, Job>,
    volume: String,
    fast: bool,
    force: bool,
    watch: bool,
) -> Reply<Summary> {
    let access = access.inner().clone();
    let job = job.inner().clone();
    blocking(move || {
        let volume = storage::normalize(&volume)?;
        access.check(&volume)?;
        ensure!(!watch || fast, "Monitoring requires an NTFS journal.");
        let cancel = Arc::new(AtomicBool::new(false));
        let (wake, stopped) = mpsc::channel();
        let _guard = job.start(Running { cancel:cancel.clone(),wake })?;
        let mut session = if fast {
            ensure!(locations::drives().iter().any(|d| d.volume == volume && d.ntfs), "Select a local NTFS drive.");
            let duration = if watch { "The reader will stay active until you stop monitoring or exit." } else { "The reader will close when the scan finishes." };
            let choice = rfd::MessageDialog::new().set_title("Authorize NTFS access")
                .set_description(format!("Allow the Orbit reader to index {volume} as administrator?\n\nThe local index will include names and sizes from protected folders. {duration}\n\nWindows will ask you to confirm the separate reader."))
                .set_buttons(rfd::MessageButtons::OkCancel).show();
            ensure!(choice == rfd::MessageDialogResult::Ok && !cancel.load(Ordering::Acquire), "Administrator access cancelled.");
            Some(Client::start(&volume, &cancel)?)
        } else { None };
        let mut first = true;
        loop {
            let result = orbit_engine::scan(&volume, fast, force && first, &cancel, &mut |stage,count| {
                let _ = app.emit("scan-progress", Progress { volume:&volume, stage, count });
            }, session.as_mut())?;
            first = false;
            let _ = app.emit("scan-updated", &result);
            if !watch || !result.journal { return Ok(result); }
            let _ = app.emit("scan-progress", Progress { volume:&volume, stage:"Monitoring changes every minute", count:0 });
            if stopped.recv_timeout(Duration::from_secs(60)).is_ok() || cancel.load(Ordering::Acquire) { return Ok(result); }
        }
    }).await
}
