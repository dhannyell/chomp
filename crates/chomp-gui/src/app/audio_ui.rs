//! Saving a bank's sounds: the shown one, or all of them, as WAV or Ogg Opus.

use super::*;
use crate::sound::Format;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// The export of a whole bank, while it runs.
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
fn folder_of(root: &std::path::Path, a: &Asset) -> PathBuf {
    let mut dest = root.to_path_buf();
    dest.extend(a.dir.split('/'));
    dest.extend(a.name.split('/').take(a.name.matches('/').count()));
    dest
}

fn base_name(a: &Asset) -> &str {
    let base = a.name.rsplit('/').next().unwrap_or(&a.name);
    base.strip_suffix(".awc").unwrap_or(base)
}

fn write(dest: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d).map_err(|e| tr_error(&e.to_string()))?;
    }
    std::fs::write(dest, bytes).map_err(|e| tr_error(&e.to_string()))
}

impl Chomp {
    pub(super) fn export_sound(&mut self, format: Format, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(s) = self.sounds.as_ref() else { return };
        let Some(bank) = s.bank.clone() else { return };
        let (id, index) = (s.id, s.index);
        let a = &lib.assets[id as usize];
        let file = format!("{}_{:08x}.{}", base_name(a), bank.sounds[index].id, format.extension());
        let a = a.clone();
        self.save_as(&a, file, cx, move |this, dest, cx| this.write_sound(bank, index, format, dest, cx));
    }

    fn write_sound(&mut self, bank: Arc<sound::Bank>, index: usize, format: Format, dest: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let out = dest.clone();
            let r = cx
                .background_executor()
                .spawn(async move {
                    let bytes = sound::export(&bank.bytes, &bank.sounds[index], format)?;
                    write(&out, &bytes)?;
                    Ok::<_, String>(bytes.len() as u64)
                })
                .await;
            this.update(cx, |this, cx| this.say_audio_saved(r, &dest, cx)).ok();
        })
        .detach();
    }

    /// The bank's tracks as one file.
    pub(super) fn export_channels(&mut self, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(s) = self.sounds.as_ref() else { return };
        let Some(bank) = s.bank.clone() else { return };
        let a = lib.assets[s.id as usize].clone();
        let file = format!("{}_all.wav", base_name(&a));
        self.save_as(&a, file, cx, move |_, dest, cx| {
            cx.spawn(async move |this, cx| {
                let out = dest.clone();
                let r = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes = sound::export_channels(&bank.bytes, &bank.sounds)?;
                        write(&out, &bytes)?;
                        Ok::<_, String>(bytes.len() as u64)
                    })
                    .await;
                this.update(cx, |this, cx| this.say_audio_saved(r, &dest, cx)).ok();
            })
            .detach();
        });
    }

    fn say_audio_saved(&mut self, r: Result<u64, String>, dest: &std::path::Path, cx: &mut Context<Self>) {
        let msg = match r {
            Ok(n) => trf("Audio saved · {} · {}", &[&human_size(n), &dest.display()]),
            Err(e) => trf("Audio export failed: {}", &[&e]),
        };
        self.say(msg, cx);
    }

    pub(super) fn cancel_bank_export(&self) {
        if let Some(job) = &self.audio_job {
            job.cancel.store(true, Relaxed);
        }
    }

    /// All the bank's sounds into a folder of their own.
    pub(super) fn export_bank(&mut self, format: Format, cx: &mut Context<Self>) {
        if self.audio_job.is_some() {
            return;
        }
        let Some(lib) = self.lib.clone() else { return };
        let Some(s) = self.sounds.as_ref() else { return };
        let Some(bank) = s.bank.clone() else { return };
        let a = &lib.assets[s.id as usize];
        // Not the bank's own name: Extract writes a file there.
        let name = format!("{}_{}", base_name(a), format.extension());
        if self.extract_asks {
            let rx = cx.prompt_for_paths(gpui::PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(paths))) = rx.await else { return };
                let Some(chosen) = paths.into_iter().next() else { return };
                this.update(cx, |this, cx| this.write_bank(bank, format, chosen.join(name), cx)).ok();
            })
            .detach();
        } else {
            let dest = folder_of(&self.extract_dir, a).join(name);
            self.write_bank(bank, format, dest, cx);
        }
    }

    fn write_bank(&mut self, bank: Arc<sound::Bank>, format: Format, folder: PathBuf, cx: &mut Context<Self>) {
        // A second folder dialog may have been open.
        if self.audio_job.is_some() {
            return;
        }
        let total = bank.sounds.len();
        let job = Arc::new(Job { total, done: AtomicUsize::new(0), cancel: AtomicBool::new(false) });
        self.audio_job = Some(job.clone());
        // Repaints the button's percentage while it runs.
        let watched = job.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                let running = this.update(cx, |this, cx| {
                    let running = this.audio_job.as_ref().is_some_and(|j| Arc::ptr_eq(j, &watched));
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
                    for (i, s) in bank.sounds.iter().enumerate() {
                        if running.cancel.load(Relaxed) {
                            break;
                        }
                        // The position keeps repeated ids apart, in the bank's order.
                        let dest = out.join(format!("{:04}_{:08x}.{}", i + 1, s.id, format.extension()));
                        match sound::export(&bank.bytes, s, format).and_then(|b| write(&dest, &b)) {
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
                this.audio_job = None;
                let mut msg = trf("{} of {} sounds saved · {}", &[&group(saved), &group(total), &folder.display()]);
                if job.cancel.load(Relaxed) {
                    msg += &format!(" · {}", tr("cancelled"));
                }
                if let Some(e) = why {
                    msg += &trf(" · {} failed: {}", &[&group(failed), &e]);
                }
                this.say(msg, cx);
            })
            .ok();
        })
        .detach();
    }
}
