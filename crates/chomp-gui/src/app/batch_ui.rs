//! Saving many files of one entry into a folder of their own: a bank's
//! sounds, a dictionary's textures. One such export runs at a time.

use super::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// The export of many files, while it runs.
pub(super) struct Job {
    total: usize,
    done: AtomicUsize,
    cancel: AtomicBool,
}

impl Job {
    pub(super) fn percent(&self) -> usize {
        self.done.load(Relaxed) * 100 / self.total.max(1)
    }
}

/// The folder the entry's files go to when no dialog asks.
fn folder_of(root: &Path, a: &Asset) -> PathBuf {
    let mut dest = root.to_path_buf();
    dest.extend(a.dir.split('/'));
    dest.extend(a.name.split('/').take(a.name.matches('/').count()));
    dest
}

pub(super) fn write_file(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d).map_err(|e| tr_error(&e.to_string()))?;
    }
    std::fs::write(dest, bytes).map_err(|e| tr_error(&e.to_string()))
}

/// What to export: `item` gives each file's name and bytes; `summary` is the
/// last message, with places for how many were saved, of how many, and where.
pub(super) struct Batch {
    pub total: usize,
    pub summary: &'static str,
    pub item: Box<dyn Fn(usize) -> Result<(String, Vec<u8>), String> + Send>,
}

impl Chomp {
    /// Writes the batch into the folder `name`, where the settings say or the
    /// dialog does.
    pub(super) fn export_batch(&mut self, a: &Asset, name: String, batch: Batch, cx: &mut Context<Self>) {
        let base = folder_of(&self.extract_dir, a);
        self.export_batch_to(base, name, batch, cx);
    }

    /// [`Chomp::export_batch`] into the folder `name` under `base`.
    pub(super) fn export_batch_to(&mut self, base: PathBuf, name: String, batch: Batch, cx: &mut Context<Self>) {
        if self.batch_job.is_some() {
            return;
        }
        if self.extract_asks {
            let rx = cx.prompt_for_paths(gpui::PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(paths))) = rx.await else { return };
                let Some(chosen) = paths.into_iter().next() else { return };
                this.update(cx, |this, cx| this.write_batch(batch, chosen.join(name), cx)).ok();
            })
            .detach();
        } else {
            self.write_batch(batch, base.join(name), cx);
        }
    }

    pub(super) fn cancel_batch(&self) {
        if let Some(job) = &self.batch_job {
            job.cancel.store(true, Relaxed);
        }
    }

    fn write_batch(&mut self, batch: Batch, folder: PathBuf, cx: &mut Context<Self>) {
        // A second folder dialog may have been open.
        if self.batch_job.is_some() {
            return;
        }
        let Batch { total, summary, item } = batch;
        let job = Arc::new(Job { total, done: AtomicUsize::new(0), cancel: AtomicBool::new(false) });
        self.batch_job = Some(job.clone());
        // Repaints the button's percentage while it runs.
        let watched = job.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                let running = this.update(cx, |this, cx| {
                    let running = this.batch_job.as_ref().is_some_and(|j| Arc::ptr_eq(j, &watched));
                    if running {
                        cx.notify();
                    }
                    running
                });
                if !running.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let (out, running) = (folder.clone(), job.clone());
            // Saved, not saved, and the first reason.
            let (saved, failed, why) = cx
                .background_executor()
                .spawn(async move {
                    let (mut saved, mut failed, mut why) = (0usize, 0usize, None);
                    for i in 0..total {
                        if running.cancel.load(Relaxed) {
                            break;
                        }
                        match item(i).and_then(|(name, bytes)| write_file(&out.join(name), &bytes)) {
                            Ok(()) => saved += 1,
                            Err(e) => {
                                failed += 1;
                                why.get_or_insert(e);
                            }
                        }
                        running.done.store(i + 1, Relaxed);
                    }
                    (saved, failed, why)
                })
                .await;
            this.update(cx, |this, cx| {
                this.batch_job = None;
                let mut msg = crate::i18n::trf(summary, &[&group(saved), &group(total), &folder.display()]);
                if job.cancel.load(Relaxed) {
                    msg += &format!(" · {}", tr("cancelled"));
                }
                if let Some(e) = why {
                    msg += &trf(" · {} failed: {}", &[&group(failed), &tr_error(&e)]);
                }
                this.say(msg, cx);
            })
            .ok();
        })
        .detach();
    }
}
